//! The stream a transition program writes on its stdout (the session's
//! transition.rs), read back there: what to do with the LCD controller's
//! overlay, the graphic window. A jailed program needs no device for it.
//!
//! Records, little-endian:
//!
//!   `F` and [`FRAME`] bytes        the whole overlay
//!   `R` x y w h colour (u16s)      a rectangle of the overlay filled
//!   `P` x y w h (u16s) start (u32) where the window is, and which pixel of
//!                                  the overlay is its top left
//!   `A` alpha (u8)                 255 opaque, 0 not shown
//!   `K` on (u8)                    [`KEY`] pixels see-through, or not
//!   `S`                            show: `P`, `A` and `K` so far take effect
//!                                  together, and that's a frame
//!
//! The overlay holds [`W`] x [`H`] pixels of RGB565. It can't show part of
//! itself off the screen, nor be empty (the i.MX21's manual, 26.2.19 and
//! 26.2.22): the window's width is a multiple of 16, and it lies on the
//! screen; [`Place::check`] says so.

/// The screen, and so the overlay.
pub const W: usize = 320;
pub const H: usize = 240;
/// A whole picture, in bytes.
pub const FRAME: usize = W * H * 2;

/// The colour that's see-through under `K`. The controller's key has six bits
/// a channel: red and blue, of five, are even and below 16, so it's the same
/// six bits however the controller widens them. The session keeps it out of
/// the outgoing screen ([`clear_of_key`]).
pub const KEY: u16 = (12 << 11) | (3 << 5) | 12;
/// [`KEY`] as the controller's key is written: 0xRRGGBB, six bits each.
pub const KEY_RGB666: u32 = (24 << 16) | (3 << 8) | 24;

/// `px` with any pixel of [`KEY`] made the nearest colour that isn't.
pub fn clear_of_key(px: u16) -> u16 {
    if px == KEY { px + (1 << 5) } else { px }
}

/// Where the window is, and what it shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    /// The pixel of the overlay at its top left, on a 32-bit boundary.
    pub start: u32,
}

impl Place {
    pub const FULL: Place = Place { x: 0, y: 0, w: W as u16, h: H as u16, start: 0 };

    /// Whether the controller can be given this: all of it on the screen, a
    /// width it can hold, and all of it in the overlay.
    pub fn check(&self) -> bool {
        let (x, y, w, h, start) =
            (self.x as usize, self.y as usize, self.w as usize, self.h as usize, self.start as usize);
        w >= 16
            && w.is_multiple_of(16)
            && h >= 1
            && x + w <= W
            && y + h <= H
            && start.is_multiple_of(2)
            && start + (h - 1) * W + w <= W * H
    }
}

/// A rectangle of the overlay, to fill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fill {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
    pub colour: u16,
}

impl Fill {
    pub fn check(&self) -> bool {
        self.x as usize + self.w as usize <= W && self.y as usize + self.h as usize <= H
    }
}

/// One record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command<'a> {
    Frame(&'a [u8]),
    Fill(Fill),
    Place(Place),
    Alpha(u8),
    Key(bool),
    Show,
}

impl Command<'_> {
    /// Appends the record to `out`.
    pub fn write(&self, out: &mut Vec<u8>) {
        let u16s = |out: &mut Vec<u8>, v: &[u16]| v.iter().for_each(|n| out.extend_from_slice(&n.to_le_bytes()));
        match self {
            Command::Frame(px) => {
                out.push(b'F');
                out.extend_from_slice(px);
            }
            Command::Fill(f) => {
                out.push(b'R');
                u16s(out, &[f.x, f.y, f.w, f.h, f.colour]);
            }
            Command::Place(p) => {
                out.push(b'P');
                u16s(out, &[p.x, p.y, p.w, p.h]);
                out.extend_from_slice(&p.start.to_le_bytes());
            }
            Command::Alpha(a) => out.extend_from_slice(&[b'A', *a]),
            Command::Key(on) => out.extend_from_slice(&[b'K', *on as u8]),
            Command::Show => out.push(b'S'),
        }
    }
}

/// The first record of `b` and how many bytes it took; None until all of it
/// has come; Err for what isn't a record.
pub fn next(b: &[u8]) -> Result<Option<(Command<'_>, usize)>, u8> {
    let Some(&op) = b.first() else { return Ok(None) };
    let len = match op {
        b'F' => 1 + FRAME,
        b'R' => 11,
        b'P' => 13,
        b'A' | b'K' => 2,
        b'S' => 1,
        _ => return Err(op),
    };
    let Some(r) = b.get(1..len) else { return Ok(None) };
    let u = |i: usize| u16::from_le_bytes([r[i], r[i + 1]]);
    let c = match op {
        b'F' => Command::Frame(r),
        b'R' => Command::Fill(Fill { x: u(0), y: u(2), w: u(4), h: u(6), colour: u(8) }),
        b'P' => Command::Place(Place {
            x: u(0),
            y: u(2),
            w: u(4),
            h: u(6),
            start: u32::from_le_bytes([r[8], r[9], r[10], r[11]]),
        }),
        b'A' => Command::Alpha(r[0]),
        b'K' => Command::Key(r[0] != 0),
        _ => Command::Show,
    };
    Ok(Some((c, len)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_come_back_as_written_and_only_whole() {
        let frame = vec![7u8; FRAME];
        let all = [
            Command::Frame(&frame),
            Command::Fill(Fill { x: 1, y: 2, w: 3, h: 4, colour: 0xabcd }),
            Command::Place(Place { x: 16, y: 1, w: 304, h: 239, start: 322 }),
            Command::Alpha(0x80),
            Command::Key(true),
            Command::Show,
        ];
        let mut out = Vec::new();
        for c in &all {
            c.write(&mut out);
        }
        let mut at = 0;
        for c in &all {
            let (got, n) = next(&out[at..]).unwrap().unwrap();
            assert_eq!(got, *c);
            for short in 0..n.min(14) {
                assert!(next(&out[at..at + short]).unwrap().is_none());
            }
            at += n;
        }
        assert_eq!(at, out.len());
        assert_eq!(next(b"Z"), Err(b'Z'));
    }

    #[test]
    fn a_place_is_all_on_the_screen_and_in_the_overlay() {
        assert!(Place::FULL.check());
        assert!(Place { x: 16, y: 0, w: 304, h: 240, start: 0 }.check());
        assert!(Place { x: 0, y: 0, w: 304, h: 240, start: 16 }.check());
        assert!(Place { x: 0, y: 0, w: 320, h: 1, start: 239 * 320 }.check());
        assert!(!Place { x: 0, y: 0, w: 0, h: 240, start: 0 }.check(), "no width");
        assert!(!Place { x: 0, y: 0, w: 320, h: 0, start: 0 }.check(), "no height");
        assert!(!Place { x: 0, y: 0, w: 300, h: 240, start: 0 }.check(), "not a multiple of 16");
        assert!(!Place { x: 16, y: 0, w: 320, h: 240, start: 0 }.check(), "past the right");
        assert!(!Place { x: 0, y: 1, w: 320, h: 240, start: 0 }.check(), "past the bottom");
        assert!(!Place { x: 0, y: 0, w: 304, h: 240, start: 1 }.check(), "not on a word");
        assert!(!Place { x: 0, y: 0, w: 320, h: 2, start: 239 * 320 }.check(), "past the overlay");
    }

    #[test]
    fn the_key_is_out_of_the_old_screen() {
        assert_ne!(clear_of_key(KEY), KEY);
        assert_eq!(clear_of_key(0x1234), 0x1234);
        assert_eq!(KEY >> 11, 12);
        assert_eq!(KEY_RGB666 >> 16, (KEY as u32 >> 11) << 1);
    }
}
