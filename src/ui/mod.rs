pub mod app_icons;
pub mod edit;
pub mod field;
pub mod hit;
pub mod glide;
pub mod hover;
pub mod scroll;
pub mod painter;
pub mod tabs;
pub mod textbox;
pub mod brand;
pub mod curves;
pub mod touch;

/// Nominal 60 Hz UI timer cadence (Win32 timers use whole milliseconds).
pub const ANIMATION_FRAME_MS: u32 = 16;
