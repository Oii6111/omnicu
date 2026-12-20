use serde::Serialize;
use windows::Win32::Foundation::RECT;

/// Half-open bounds in physical primary-display pixels.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize)]
pub struct Area {
    pub x: i32,
    pub y: i32,
    pub r: i32,
    pub b: i32,
}

impl From<RECT> for Area {
    fn from(v: RECT) -> Self {
        Self::new(v.left, v.top, v.right, v.bottom)
    }
}
impl Area {
    pub fn new(x: i32, y: i32, r: i32, b: i32) -> Self {
        Self { x, y, r, b }
    }
    pub fn size(w: u32, h: u32) -> Self {
        Self::new(0, 0, w as i32, h as i32)
    }
    pub fn width(self) -> u32 {
        (self.r - self.x).max(0) as u32
    }
    pub fn height(self) -> u32 {
        (self.b - self.y).max(0) as u32
    }
    pub fn pixels(self) -> u32 {
        self.width() * self.height()
    }
    pub fn intersect(self, v: Self) -> Option<Self> {
        let a = Self::new(
            self.x.max(v.x),
            self.y.max(v.y),
            self.r.min(v.r),
            self.b.min(v.b),
        );
        (a.x < a.r && a.y < a.b).then_some(a)
    }
    pub fn pad(self, n: i32) -> Self {
        Self::new(self.x - n, self.y - n, self.r + n, self.b + n)
    }
    pub fn union(self, v: Self) -> Self {
        Self::new(
            self.x.min(v.x),
            self.y.min(v.y),
            self.r.max(v.r),
            self.b.max(v.b),
        )
    }
    pub fn contains(self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.r && y >= self.y && y < self.b
    }
    pub fn pieces(self, cover: Self, out: &mut Vec<Self>) {
        if let Some(c) = self.intersect(cover) {
            for a in [
                Self::new(self.x, self.y, self.r, c.y),
                Self::new(self.x, c.b, self.r, self.b),
                Self::new(self.x, c.y, c.x, c.b),
                Self::new(c.r, c.y, self.r, c.b),
            ] {
                if a.pixels() > 0 {
                    out.push(a)
                }
            }
        } else {
            out.push(self)
        }
    }
    pub fn normalized(self, x: u16, y: u16) -> Option<(i32, i32)> {
        if x > 1000 || y > 1000 || self.pixels() == 0 {
            return None;
        }
        Some((
            self.x + ((self.width() - 1) * x as u32 + 500) as i32 / 1000,
            self.y + ((self.height() - 1) * y as u32 + 500) as i32 / 1000,
        ))
    }
}

/// Keep far-away changes separate rather than paying for a giant bounding box.
pub fn coalesce(regions: &mut Vec<Area>, mut add: Area, gap: i32) {
    if add.pixels() == 0 {
        return;
    }
    let mut i = 0;
    while i < regions.len() {
        let other = regions[i];
        let both = other.union(add);
        if other.pad(gap).intersect(add).is_some()
            && both.pixels() <= (other.pixels() + add.pixels()) * 2
        {
            add = both;
            regions.swap_remove(i);
            i = 0;
        } else {
            i += 1
        }
    }
    regions.push(add);
}
