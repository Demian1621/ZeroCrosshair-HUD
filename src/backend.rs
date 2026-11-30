//! Decoupled overlay presentation backend trait and 32-bit premultiplied BGRA surface.
//! Keeping presentation behind `OverlayBackend` allows future backends (such as an optional
//! Xbox Game Bar widget) to plug into the engine without touching core rendering or profile logic.

/// Top-down 32-bit premultiplied BGRA surface buffer ready for Win32 `UpdateLayeredWindow`.
#[derive(Debug, Clone)]
pub struct BgraSurface {
    pub width: u32,
    pub height: u32,
    /// Row-major pixels in `[B, G, R, A]` order where `B, G, R <= A`.
    pub pixels: Vec<u8>,
}

impl BgraSurface {
    /// Creates an empty transparent surface of the requested dimensions.
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize) * (height as usize) * 4;
        Self {
            width,
            height,
            pixels: vec![0u8; len],
        }
    }
}

/// Abstract overlay surface presenter.
pub trait OverlayBackend {
    /// Uploads a new premultiplied BGRA surface and positions the overlay at `(x, y)` in physical pixels.
    fn apply_surface(&mut self, surface: &BgraSurface, x: i32, y: i32) -> Result<(), String>;

    /// Updates only the physical screen origin and bounding size of the overlay window.
    fn set_position(&mut self, x: i32, y: i32, width: i32, height: i32) -> Result<(), String>;

    /// Passes fine pixel offsets (`offset_x`, `offset_y`) to backends that center themselves
    /// (such as Xbox Game Bar) rather than positioning a Win32 HWND directly.
    fn set_offsets(&mut self, _offset_x: i32, _offset_y: i32) {}

    /// Shows or hides the overlay without activating or stealing focus.
    fn set_visible(&mut self, visible: bool);

    /// Returns whether the overlay window is currently shown.
    fn is_visible(&self) -> bool;
}
