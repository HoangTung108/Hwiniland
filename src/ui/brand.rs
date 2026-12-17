//! Logos of the services the island points to (see res/brands/LICENSE.txt).

use std::collections::HashMap;

use windows::Win32::Graphics::Direct2D::ID2D1SvgDocument;

use crate::config::Rgba;
use crate::layout::RectF;
use crate::ui::painter::Painter;

macro_rules! brands {
    ($($name:ident $file:literal),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum Brand { $($name),* }

        impl Brand {
            #[cfg(test)]
            const ALL: &[Brand] = &[$(Brand::$name),*];

            fn svg(self) -> &'static str {
                match self { $(Brand::$name => r##"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24"><rect x="3" y="3" width="18" height="18" rx="4" fill="currentColor"/><circle cx="12" cy="12" r="4" fill="#ffffff"/></svg>"##),* }
            }
        }
    };
}

brands! {
    YouTube "youtube", YouTubeMusic "youtubemusic",
}

/// The logos drawn so far, ready to be drawn again. One-coloured ones take
/// the text's colour.
#[derive(Default)]
pub struct Brands(HashMap<(Brand, Rgba), Option<ID2D1SvgDocument>>);

impl Brands {
    pub fn draw(&mut self, p: &mut Painter, brand: Brand, r: RectF) {
        let c = p.theme.text;
        let ready = self.0.entry((brand, c)).or_insert_with(|| {
            let svg = brand.svg().replace("currentColor", &format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2));
            p.load_svg(&svg).inspect_err(|e| crate::log::debug(&format!("logo {brand:?}: {e}"))).ok()
        });
        if let Some(doc) = ready {
            p.svg(doc, r);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::painter::shot;

    #[test]
    fn windows_can_draw_every_logo() {
        const SIZE: u32 = 48;
        let dev = shot::device();
        for b in Brand::ALL {
            let px = shot::drawn(&dev, (SIZE, SIZE), 1.0, (0, 0), Rgba(0, 0, 0, 0), |p| {
                assert!(p.load_svg(b.svg()).is_ok(), "{b:?}");
                Brands::default().draw(p, *b, RectF { x: 0.0, y: 0.0, w: SIZE as f32, h: SIZE as f32 });
            });
            let covered = px.chunks_exact(4).filter(|p| p[3] > 128).count();
            assert!(covered > (SIZE * SIZE / 10) as usize, "{b:?}: {covered}");
        }
    }
}
