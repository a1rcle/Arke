use crate::{
    App, Bounds, Element, ElementId, GlobalElementId, InspectorElementId, LayoutId, ObjectFit,
    Pixels, Style, StyleRefinement, Styled, Window,
};
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_foundation::CFRetained;
#[cfg(any(target_os = "macos", target_os = "ios"))]
use objc2_core_video::{CVPixelBuffer, CVPixelBufferGetHeight, CVPixelBufferGetWidth};
use refineable::Refineable;
#[cfg(target_os = "windows")]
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

/// A surface element.
pub struct Surface {
    source: SurfaceSource,
    object_fit: ObjectFit,
    style: StyleRefinement,
}

/// Create a new surface element.
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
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
            not(any(target_os = "macos", target_os = "ios", target_os = "windows")),
            allow(unused_variables)
        )]
        bounds: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        #[cfg_attr(
            not(any(target_os = "macos", target_os = "ios", target_os = "windows")),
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
