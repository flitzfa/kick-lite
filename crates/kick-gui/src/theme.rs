//! Binary Telemetry — Design Tokens for Kick Lite (`iced`)
//! 90% obsidian void (#000000 / #0A0A0C), 10% spectral signal, 0px sharp geometry, 1px hairlines.

use iced::font::{Family, Weight};
use iced::widget::{button, checkbox, container, pick_list, slider, text_input};
use iced::{Background, Border, Color, Font, Theme};

// --- Surfaces ---
pub const BG_VOID: Color = Color::from_rgb(0.0, 0.0, 0.0); // #000000
pub const BG_PANEL: Color = Color::from_rgb(0.039, 0.039, 0.047); // #0A0A0C
pub const BG_CARD: Color = Color::from_rgb(0.063, 0.063, 0.078); // #101014
pub const BG_CONTROL: Color = Color::from_rgb(0.094, 0.094, 0.118); // #18181E
pub const BG_CONTROL_HOVER: Color = Color::from_rgb(0.141, 0.141, 0.173); // #24242C
pub const BG_CHAT_ROW_ALT: Color = Color::from_rgb(0.055, 0.055, 0.067);

// --- Borders & Reticles ---
pub const BORDER_HAIRLINE: Color = Color::from_rgb(0.141, 0.141, 0.165); // #24242A
pub const BORDER_TICK: Color = Color::from_rgb(0.282, 0.282, 0.322); // #484852
pub const BORDER_STRONG: Color = Color::from_rgb(0.439, 0.439, 0.486); // #70707C
pub const BORDER_ACTIVE: Color = Color::from_rgb(0.941, 0.941, 0.957); // #F0F0F4

// --- Typography Ink ---
pub const TEXT_PRIMARY: Color = Color::from_rgb(0.957, 0.957, 0.965); // #F4F4F6
pub const TEXT_SECONDARY: Color = Color::from_rgb(0.604, 0.604, 0.651); // #9A9AA6
pub const TEXT_MUTED: Color = Color::from_rgb(0.361, 0.361, 0.408); // #5C5C68
pub const TEXT_DISABLED: Color = Color::from_rgb(0.204, 0.204, 0.235); // #34343C

// --- Spectral Signal Palette (ONLY for active states, telemetry, waveforms, LEDs) ---
pub const SPECTRAL_RED: Color = Color::from_rgb(0.941, 0.188, 0.125); // #F03020
pub const SPECTRAL_ORANGE: Color = Color::from_rgb(0.941, 0.502, 0.0); // #F08000
pub const SPECTRAL_YELLOW: Color = Color::from_rgb(0.941, 0.847, 0.0); // #F0D800
pub const SPECTRAL_GREEN: Color = Color::from_rgb(0.0, 0.878, 0.251); // #00E040
pub const SPECTRAL_CYAN: Color = Color::from_rgb(0.0, 0.800, 0.941); // #00CCF0
pub const SPECTRAL_COBALT: Color = Color::from_rgb(0.157, 0.314, 0.941); // #2850F0
pub const SPECTRAL_MAGENTA: Color = Color::from_rgb(0.941, 0.220, 0.690); // #F038B0

// --- Fonts ---
// Monospace HUD for titles, buttons, counters, telemetry (tabular numbers)
pub const FONT_MONO: Font = Font {
    family: Family::Name("Cascadia Mono"),
    weight: Weight::Normal,
    ..Font::DEFAULT
};

pub const FONT_MONO_BOLD: Font = Font {
    family: Family::Name("Cascadia Mono"),
    weight: Weight::Bold,
    ..Font::DEFAULT
};

// Crisp native sans for chat messages & long titles
pub const FONT_UI: Font = Font {
    family: Family::Name("Segoe UI"),
    weight: Weight::Normal,
    ..Font::DEFAULT
};

pub const FONT_UI_SEMIBOLD: Font = Font {
    family: Family::Name("Segoe UI"),
    weight: Weight::Semibold,
    ..Font::DEFAULT
};

pub fn app_theme() -> Theme {
    Theme::custom(
        "Binary Telemetry".to_string(),
        iced::theme::Palette {
            background: BG_VOID,
            text: TEXT_PRIMARY,
            primary: SPECTRAL_CYAN,
            success: SPECTRAL_GREEN,
            danger: SPECTRAL_RED,
        },
    )
}

pub fn bar_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_PANEL)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

pub fn video_stage_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_VOID)),
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

/// Workaround for `iced_tiny_skia 0.13.0` `Item::Group` damage bug (where `group_bounds` in local
/// coords is intersected with transformed window coords, freezing the bottom `TOP_BAR_HEIGHT` px
/// of translated canvases). An invisible sub-1/255 float delta on the enclosing quad forces exact
/// full-rect repainting every frame with zero visual difference.
pub fn scope_banner_style(parity: bool) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(Background::Color(Color::from_rgb(
            0.0,
            0.0,
            if parity { 0.0001 } else { 0.0 },
        ))),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

pub fn sidebar_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_PANEL)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

pub fn module_card_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_CARD)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(TEXT_PRIMARY),
        ..Default::default()
    }
}

pub fn chat_row_alt_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_CHAT_ROW_ALT)),
        border: Border {
            color: Color::TRANSPARENT,
            width: 0.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn telemetry_box_style(_theme: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(BG_VOID)),
        border: Border {
            color: BORDER_HAIRLINE,
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(TEXT_SECONDARY),
        ..Default::default()
    }
}

pub fn signal_badge_style(accent: Color) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(Background::Color(BG_VOID)),
        border: Border {
            color: accent,
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(accent),
        ..Default::default()
    }
}

pub fn live_led_style(alpha: f32) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(Background::Color(Color {
            a: alpha.clamp(0.25, 1.0),
            ..SPECTRAL_RED
        })),
        border: Border {
            radius: 9999.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

pub fn signal_led_style(color: Color, alpha: f32) -> impl Fn(&Theme) -> container::Style {
    move |_theme: &Theme| container::Style {
        background: Some(Background::Color(Color {
            a: alpha.clamp(0.25, 1.0),
            ..color
        })),
        border: Border {
            radius: 9999.0.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// `.bt-btn--primary`: solid #F4F4F6 -> flips to spectral cyan #00CCF0 on hover
pub fn primary_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border, text_col) = match status {
        button::Status::Hovered => (SPECTRAL_CYAN, SPECTRAL_CYAN, BG_VOID),
        button::Status::Pressed => (SPECTRAL_GREEN, SPECTRAL_GREEN, BG_VOID),
        button::Status::Disabled => (BG_CONTROL, BORDER_HAIRLINE, TEXT_DISABLED),
        button::Status::Active => (TEXT_PRIMARY, TEXT_PRIMARY, BG_VOID),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: text_col,
        border: Border {
            color: border,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

/// `.bt-btn`: quantized 0px HUD button
pub fn hud_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border, text_col) = match status {
        button::Status::Hovered => (BG_CONTROL_HOVER, BORDER_STRONG, TEXT_PRIMARY),
        button::Status::Pressed => (BG_VOID, SPECTRAL_CYAN, SPECTRAL_CYAN),
        button::Status::Disabled => (BG_CARD, BORDER_HAIRLINE, TEXT_DISABLED),
        button::Status::Active => (BG_CONTROL, BORDER_HAIRLINE, TEXT_PRIMARY),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: text_col,
        border: Border {
            color: border,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

/// Selected tab / active quality button: crisp active border + cyan signal text
pub fn active_hud_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border, text_col) = match status {
        button::Status::Hovered => (BG_CONTROL_HOVER, SPECTRAL_CYAN, SPECTRAL_CYAN),
        _ => (BG_VOID, BORDER_ACTIVE, SPECTRAL_CYAN),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: text_col,
        border: Border {
            color: border,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn danger_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border, text_col) = match status {
        button::Status::Hovered => (SPECTRAL_RED, SPECTRAL_RED, BG_VOID),
        button::Status::Pressed => (Color::from_rgb(0.75, 0.12, 0.08), SPECTRAL_RED, TEXT_PRIMARY),
        _ => (BG_VOID, SPECTRAL_RED, SPECTRAL_RED),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: text_col,
        border: Border {
            color: border,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

/// Subtle remove button (`x`) that stays muted until hovered, avoiding visual noise.
pub fn ghost_danger_button(_theme: &Theme, status: button::Status) -> button::Style {
    let (bg, border, text_col) = match status {
        button::Status::Hovered => (BG_VOID, SPECTRAL_RED, SPECTRAL_RED),
        button::Status::Pressed => (SPECTRAL_RED, SPECTRAL_RED, BG_VOID),
        _ => (BG_PANEL, BORDER_HAIRLINE, TEXT_MUTED),
    };
    button::Style {
        background: Some(Background::Color(bg)),
        text_color: text_col,
        border: Border {
            color: border,
            width: 1.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    }
}

pub fn hud_input(_theme: &Theme, status: text_input::Status) -> text_input::Style {
    let (bg, border_color) = match status {
        text_input::Status::Focused => (BG_VOID, SPECTRAL_CYAN),
        text_input::Status::Hovered => (BG_CONTROL_HOVER, BORDER_STRONG),
        _ => (BG_CONTROL, BORDER_HAIRLINE),
    };
    text_input::Style {
        background: Background::Color(bg),
        border: Border {
            color: border_color,
            width: 1.0,
            radius: 0.0.into(),
        },
        icon: TEXT_MUTED,
        placeholder: TEXT_MUTED,
        value: TEXT_PRIMARY,
        selection: Color {
            a: 0.35,
            ..SPECTRAL_CYAN
        },
    }
}

pub fn hud_slider(_theme: &Theme, status: slider::Status) -> slider::Style {
    let handle_color = match status {
        slider::Status::Hovered | slider::Status::Dragged => SPECTRAL_CYAN,
        slider::Status::Active => TEXT_PRIMARY,
    };
    slider::Style {
        rail: slider::Rail {
            backgrounds: (
                Background::Color(SPECTRAL_CYAN),
                Background::Color(BORDER_HAIRLINE),
            ),
            width: 2.0,
            border: Border {
                radius: 0.0.into(),
                ..Default::default()
            },
        },
        handle: slider::Handle {
            shape: slider::HandleShape::Rectangle {
                width: 8,
                border_radius: 0.0.into(),
            },
            background: Background::Color(handle_color),
            border_width: 1.0,
            border_color: BG_VOID,
        },
    }
}

pub fn hud_checkbox(_theme: &Theme, status: checkbox::Status) -> checkbox::Style {
    let is_checked = matches!(
        status,
        checkbox::Status::Active { is_checked: true }
            | checkbox::Status::Hovered { is_checked: true }
    );
    let border_col = match status {
        checkbox::Status::Hovered { .. } => SPECTRAL_CYAN,
        _ if is_checked => SPECTRAL_CYAN,
        _ => BORDER_TICK,
    };
    checkbox::Style {
        background: Background::Color(if is_checked { BG_VOID } else { BG_CONTROL }),
        icon_color: SPECTRAL_CYAN,
        border: Border {
            color: border_col,
            width: 1.0,
            radius: 0.0.into(),
        },
        text_color: Some(TEXT_SECONDARY),
    }
}

pub fn hud_pick_list(_theme: &Theme, status: pick_list::Status) -> pick_list::Style {
    let border_col = match status {
        pick_list::Status::Hovered | pick_list::Status::Opened => SPECTRAL_CYAN,
        pick_list::Status::Active => BORDER_HAIRLINE,
    };
    pick_list::Style {
        text_color: TEXT_PRIMARY,
        placeholder_color: TEXT_MUTED,
        handle_color: SPECTRAL_CYAN,
        background: Background::Color(BG_CONTROL),
        border: Border {
            color: border_col,
            width: 1.0,
            radius: 0.0.into(),
        },
    }
}

/// Parses `#RRGGBB` hex colors from Kick chat senders, ensuring crisp legibility on obsidian `#0A0A0C`.
pub fn parse_hex_color(hex: Option<&str>) -> Color {
    let Some(raw) = hex else {
        return SPECTRAL_CYAN;
    };
    let clean = raw.trim().trim_start_matches('#');
    if clean.len() != 6 {
        return SPECTRAL_CYAN;
    }
    let Ok(r) = u8::from_str_radix(&clean[0..2], 16) else {
        return SPECTRAL_CYAN;
    };
    let Ok(g) = u8::from_str_radix(&clean[2..4], 16) else {
        return SPECTRAL_CYAN;
    };
    let Ok(b) = u8::from_str_radix(&clean[4..6], 16) else {
        return SPECTRAL_CYAN;
    };

    let lift = |c: u8| -> f32 {
        let f = c as f32 / 255.0;
        0.34 + f * 0.66
    };
    Color::from_rgb(lift(r), lift(g), lift(b))
}
