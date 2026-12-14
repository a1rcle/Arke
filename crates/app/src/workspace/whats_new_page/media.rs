//! A highlight's picture on What's new: one for the light theme and one for the dark, the card's
//! background. Nothing is decoded before the card is on screen, and the pictures leave memory and
//! the GPU when the page closes.

use std::sync::Arc;

use gpui::{
    Bounds, Context, Corners, Entity, IntoElement, ObjectFit, Pixels, RenderImage, Subscription,
    canvas, prelude::*,
};

use crate::theme;
use crate::whats_new::Media;

/// One theme's picture.
#[derive(Default)]
enum Picture {
    /// Not on screen yet.
    #[default]
    Waiting,
    Decoding,
    Ready(Arc<RenderImage>),
    /// It didn't decode: not tried again.
    Failed,
}

/// One card's pictures.
pub(crate) struct CardMedia {
    media: Media,
    /// The light theme's and the dark theme's.
    pictures: [Picture; 2],
    _release: Subscription,
}

impl CardMedia {
    pub(crate) fn new(media: Media, cx: &mut Context<Self>) -> Self {
        Self {
            media,
            pictures: [Picture::Waiting, Picture::Waiting],
            // The page closed: out of memory and out of every window's GPU atlas.
            _release: cx.on_release(|this, cx| {
                for picture in &mut this.pictures {
                    if let Picture::Ready(image) = std::mem::take(picture) {
                        crate::media::drop_image_later(image, cx);
                    }
                }
            }),
        }
    }

    /// Drawn on screen in the dark theme or the light one: decodes that picture, once.
    fn on_screen(&mut self, dark: bool, cx: &mut Context<Self>) {
        let at = usize::from(dark);
        if !matches!(self.pictures[at], Picture::Waiting) {
            return;
        }
        let bytes = self.media.of(dark);
        let decoded = cx.background_spawn(async move { decode(&bytes) });
        self.pictures[at] = Picture::Decoding;
        cx.spawn(async move |this, cx| {
            let image = decoded.await;
            let _ = this.update(cx, |this, cx| {
                this.pictures[at] = image.map_or(Picture::Failed, Picture::Ready);
                cx.notify();
            });
        })
        .detach();
    }
}

/// `media`'s picture for the theme showing, filling its parent: as large as covers it, what
/// doesn't fit cut off on the left (where a picture leaves room for the card's text).
pub(crate) fn picture(
    media: &Entity<CardMedia>,
    corners: Corners<Pixels>,
    cx: &gpui::App,
) -> impl IntoElement {
    let dark = theme::is_dark();
    let shown = &media.read(cx).pictures[usize::from(dark)];
    let image = match shown {
        Picture::Ready(image) => Some(Arc::clone(image)),
        _ => None,
    };
    let waits = matches!(shown, Picture::Waiting);
    let media = media.downgrade();
    canvas(
        move |bounds, window, cx| {
            if waits && window.content_mask().bounds.intersects(&bounds) {
                cx.defer(move |cx| {
                    let _ = media.update(cx, |media, cx| media.on_screen(dark, cx));
                });
            }
        },
        move |bounds, (), window, _| {
            let Some(image) = image else {
                return;
            };
            let fit = right_aligned(bounds, ObjectFit::Cover.get_bounds(bounds, image.size(0)));
            if let Err(err) = window.paint_image(bounds, fit, corners, image, 0, false) {
                log::debug!("What's new picture not drawn: {err}");
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

/// `fit` (a picture covering `bounds`) moved so both end at the same right edge.
fn right_aligned(bounds: Bounds<Pixels>, mut fit: Bounds<Pixels>) -> Bounds<Pixels> {
    fit.origin.x = bounds.right() - fit.size.width;
    fit
}

/// A WebP in the BGRA order GPUI draws.
fn decode(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    let image = arke_core::thumbs::load_image(bytes, image::ImageFormat::WebP).ok()?;
    let mut pixels = image.into_rgba8();
    for pixel in pixels.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])))
}

#[cfg(test)]
mod tests {
    use gpui::{point, px, size};

    use super::*;

    #[test]
    fn pictures_decode_in_the_order_gpui_draws() {
        let image = image::RgbaImage::from_pixel(16, 9, image::Rgba([10, 20, 30, 255]));
        let mut out = std::io::Cursor::new(Vec::new());
        image.write_to(&mut out, image::ImageFormat::WebP).unwrap();
        let decoded = decode(&out.into_inner()).unwrap();
        // Red and blue change places.
        assert_eq!(&decoded.as_bytes(0).unwrap()[..4], &[30, 20, 10, 255]);
        assert!(decode(b"not a picture").is_none());
    }

    #[test]
    fn what_doesnt_fit_is_cut_off_on_the_left() {
        let card = Bounds::new(point(px(10.), px(0.)), size(px(100.), px(100.)));
        let cover = Bounds::new(point(px(-40.), px(0.)), size(px(200.), px(100.)));
        let fit = right_aligned(card, cover);
        assert_eq!(fit.right(), card.right());
        assert_eq!(fit.size, cover.size);
    }
}
