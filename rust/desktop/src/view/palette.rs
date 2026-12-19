//! Account Overview's dark web palette, in CSS sRGB.
use rune::{Color, color::hex};

fn css(value: &str) -> Color {
    hex(value).expect("valid palette color")
}
pub fn bg() -> Color {
    css("#1e1e1e")
}
pub fn surface() -> Color {
    css("#242424")
}
pub fn control() -> Color {
    css("#303030")
}
pub fn line() -> Color {
    css("#383838")
}
pub fn ink() -> Color {
    css("#f3f3f3")
}
pub fn muted() -> Color {
    css("#b1b1b1")
}
pub fn online() -> Color {
    css("#00a63e")
}
pub fn success() -> Color {
    css("#00dc82")
}
pub fn warning() -> Color {
    css("#fbbf24")
}
pub fn progress() -> Color {
    css("#008000")
}
pub fn track() -> Color {
    css("#767676")
}

// frontend/app/components/AccountOverview/StatBar.vue
pub fn health() -> Color {
    css("#ef4444")
}
pub fn stamina() -> Color {
    css("#b69c00")
}

// `.dark` tier tokens in frontend/app/assets/css/custom.css.
pub fn tier_color(tier: Option<i32>, fallback: Color) -> Color {
    css(match tier {
        Some(1) => "#bdbdbd",
        Some(2) => "#ff9800",
        Some(3) => "#4caf50",
        Some(4) => "#2196f3",
        Some(5) => "#9c27b0",
        Some(6) => "#f44336",
        Some(7) => "#ffeb3b",
        Some(8) => "#00bcd4",
        Some(9) => "#606060",
        Some(10) => "#ffffff",
        _ => return fallback,
    })
}
