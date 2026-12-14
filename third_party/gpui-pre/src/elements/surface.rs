use crate::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId, ObjectFit,
    Pixels, Style, StyleRefinement, Styled, Window,
};
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_foundation::CFRetained;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};
use refineable::Refineable;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "freebsd"))]
use std::sync::Arc;

/// A source of a surface's content.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SurfaceSource {
    /// A CoreVideo image buffer
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    Surface(CFRetained<CVPixelBuffer>),
    /// Arke: a Direct3D 11 texture another process draws into and shares (Windows)
    #[cfg(target_os = "windows")]
    SharedTexture(SharedTexture),
    /// Arke: NV12 frames another process decodes into memory it shares (Linux)
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    SharedFrames(SharedFrames),
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
impl From<CFRetained<CVPixelBuffer>> for SurfaceSource {
    fn from(value: CFRetained<CVPixelBuffer>) -> Self {
        SurfaceSource::Surface(value)
    }
}

/// Arke: a ring of Direct3D 11 textures another process draws into (a video player, say) and
/// shares with this one through NT handles, one of which holds the frame to draw.
///
/// The textures are BGRA (`DXGI_FORMAT_B8G8R8A8_UNORM`), made on the adapter this process renders
/// with, with `D3D11_RESOURCE_MISC_SHARED_NTHANDLE | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX`. Both
/// sides hold a texture's keyed mutex with key 0 while they use it: the producer while it writes a
/// frame, the renderer while it draws one, so neither sees half a frame. The renderer opens the
/// ring once (`ID3D11Device1::OpenSharedResource1`) on the first frame that draws it and lets it go
/// on the first frame that doesn't; the handles stay the caller's to close.
///
/// Which texture holds the frame is read when the scene is presented, not when it is painted: a
/// new frame only needs its index stored in [`SharedTexture::current`] and
/// [`Window::request_present`], so no view renders again for it.
#[cfg(target_os = "windows")]
#[derive(Clone, Debug)]
pub struct SharedTexture {
    /// Names the ring: textures opened for one id are never used for another, even when a handle
    /// value comes back for a later ring after the first one's were closed.
    pub id: u64,
    /// The ring's textures, as NT handles valid in this process.
    pub handles: Arc<[u64]>,
    /// Which of them holds the frame to draw (an index into `handles`).
    pub current: Arc<std::sync::atomic::AtomicUsize>,
    /// The textures' width in pixels.
    pub width: u32,
    /// The textures' height in pixels.
    pub height: u32,
}

#[cfg(target_os = "windows")]
impl SharedTexture {
    /// The texture holding the frame to draw.
    pub fn current_index(&self) -> usize {
        self.current.load(std::sync::atomic::Ordering::Acquire)
    }
}

#[cfg(target_os = "windows")]
impl PartialEq for SharedTexture {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && Arc::ptr_eq(&self.current, &other.current)
            && self.handles == other.handles
            && (self.width, self.height) == (other.width, other.height)
    }
}

#[cfg(target_os = "windows")]
impl Eq for SharedTexture {}

#[cfg(target_os = "windows")]
impl From<SharedTexture> for SurfaceSource {
    fn from(value: SharedTexture) -> Self {
        SurfaceSource::SharedTexture(value)
    }
}

/// Arke: frames another process decodes into memory it shares with this one (a video player,
/// say), drawn from NV12 (Linux).
///
/// The renderer asks [`SharedFrames::source`] for the frame to draw when the scene is presented,
/// not when it is painted: for a new frame it is enough to call [`Window::request_present`], and
/// no view renders again. It copies a frame into textures of its own only when the frame's serial
/// differs from the one it copied last for this id, and keeps those textures while frames of the
/// id are drawn.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[derive(Clone)]
pub struct SharedFrames {
    /// Names the frames: textures made for one id are never used for another.
    pub id: u64,
    /// The frames' width in pixels, which the element fits.
    pub width: u32,
    /// The frames' height in pixels.
    pub height: u32,
    /// Where the frame to draw is read.
    pub source: Arc<dyn FrameSource>,
}

/// Arke: gives the renderer the frame of a [`SharedFrames`] to draw (Linux).
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
pub trait FrameSource: Send + Sync {
    /// Calls `draw` with the frame to draw now, if there is one, while it may be read (its
    /// producer doesn't write it meanwhile). The renderer calls it as it presents a scene.
    fn read(&self, draw: &mut dyn FnMut(&Nv12Frame<'_>));
}

/// Arke: a picture in NV12, as a [`FrameSource`] gives it: a plane of luma samples, then a
/// plane of interleaved Cb and Cr samples at half the resolution both ways (rounded up).
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[derive(Clone, Copy, Debug)]
pub struct Nv12Frame<'a> {
    /// New for each frame: the same serial is the same picture, which isn't copied again.
    pub serial: u64,
    /// The picture's width in pixels.
    pub width: u32,
    /// The picture's height in pixels.
    pub height: u32,
    /// `height` rows of `y_stride` bytes, each starting with `width` samples.
    pub y: &'a [u8],
    /// See `y`.
    pub y_stride: u32,
    /// `height / 2` rows (rounded up) of `cb_cr_stride` bytes, each starting with `width / 2`
    /// (rounded up) pairs of Cb and Cr.
    pub cb_cr: &'a [u8],
    /// See `cb_cr`.
    pub cb_cr_stride: u32,
    /// How its YCbCr turns into RGB.
    pub matrix: YCbCrMatrix,
    /// Whether its samples use the full 0 to 255 range, rather than video's 16 to 235 (chroma
    /// 16 to 240).
    pub full_range: bool,
}

/// Arke: the matrix that turns an [`Nv12Frame`]'s YCbCr into RGB.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum YCbCrMatrix {
    /// ITU-R BT.601 (standard definition).
    #[default]
    Bt601,
    /// ITU-R BT.709 (high definition).
    Bt709,
    /// ITU-R BT.2020 (ultra high definition).
    Bt2020,
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl std::fmt::Debug for SharedFrames {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedFrames")
            .field("id", &self.id)
            .field("width", &self.width)
            .field("height", &self.height)
            .finish_non_exhaustive()
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl PartialEq for SharedFrames {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && Arc::ptr_eq(&self.source, &other.source)
            && (self.width, self.height) == (other.width, other.height)
    }
}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl Eq for SharedFrames {}

#[cfg(any(target_os = "linux", target_os = "freebsd"))]
impl From<SharedFrames> for SurfaceSource {
    fn from(value: SharedFrames) -> Self {
        SurfaceSource::SharedFrames(value)
    }
}

/// A surface element.
pub struct Surface {
    source: SurfaceSource,
    object_fit: ObjectFit,
    style: StyleRefinement,
}

/// Create a new surface element.
#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    target_os = "linux",
    target_os = "freebsd"
))]
pub fn surface(source: impl Into<SurfaceSource>) -> Surface {
    Surface {
        source: source.into(),
        object_fit: ObjectFit::Contain,
        style: Default::default(),
    }
}

impl Surface {
    /// Set the object fit for the image.
    pub fn object_fit(mut self, object_fit: ObjectFit) -> Self {
        self.object_fit = object_fit;
        self
    }
}

impl Element for Surface {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.refine(&self.style);
        let layout_id = window.request_layout(style, [], cx);
        (layout_id, ())
    }

    fn prepaint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        #[cfg_attr(
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "windows",
                target_os = "linux",
                target_os = "freebsd"
            )),
            allow(unused_variables)
        )]
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        #[cfg_attr(
            not(any(
                target_os = "macos",
                target_os = "ios",
                target_os = "windows",
                target_os = "linux",
                target_os = "freebsd"
            )),
            allow(unused_variables)
        )]
        window: &mut Window,
        _: &mut App,
    ) {
        match &self.source {
            #[cfg(any(target_os = "macos", target_os = "ios"))]
            SurfaceSource::Surface(surface) => {
                let size = crate::size(
                    CVPixelBufferGetWidth(surface).into(),
                    CVPixelBufferGetHeight(surface).into(),
                );
                let new_bounds = self.object_fit.get_bounds(bounds, size);
                // TODO: Add support for corner_radii
                window.paint_surface(new_bounds, surface.clone());
            }
            // Arke: fitted like an image (letterboxed with `ObjectFit::Contain`); an empty ring
            // draws nothing.
            #[cfg(target_os = "windows")]
            SurfaceSource::SharedTexture(texture) => {
                if texture.width == 0 || texture.height == 0 || texture.handles.is_empty() {
                    return;
                }
                let size = crate::size(texture.width.into(), texture.height.into());
                let new_bounds = self.object_fit.get_bounds(bounds, size);
                window.paint_shared_texture(new_bounds, texture.clone());
            }
            // Arke: fitted the same way; frames of no size draw nothing.
            #[cfg(any(target_os = "linux", target_os = "freebsd"))]
            SurfaceSource::SharedFrames(frames) => {
                if frames.width == 0 || frames.height == 0 {
                    return;
                }
                let size = crate::size(frames.width.into(), frames.height.into());
                let new_bounds = self.object_fit.get_bounds(bounds, size);
                window.paint_shared_frames(new_bounds, frames.clone());
            }
            #[allow(unreachable_patterns)]
            _ => {}
        }
    }
}

impl Styled for Surface {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}
