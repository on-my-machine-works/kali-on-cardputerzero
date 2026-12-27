//! Runtime UI palette selection (`Kali Dark`, `OG Flipper`, `Flipper Mono`,
//! `Catppuccin Mocha`).
//!
//! All colour hex values originate solely in `tokens.toml` (`[color]`,
//! `[palette.og_flipper]`, `[palette.flipper_mono]`, `[palette.catppuccin_mocha]`)
//! and are compiled by `flipper-tokens` into `theme::palette::*` and
//! `apply_slint_palette!`.
//!
//! The chosen theme is persisted to `$XDG_CONFIG_HOME/czctl/theme` so both `czctl`
//! and hosted Wayland `flipctl-app` clients stay in sync live without restarting
//! services.

use std::sync::atomic::{AtomicU8, Ordering};

use crate::pixel::Gray8;
use crate::theme::{palette, Palette};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum ThemeChoice {
    #[default]
    KaliDark = 0,
    OgFlipper = 1,
    FlipperMono = 2,
    CatppuccinMocha = 3,
}

impl ThemeChoice {
    pub const ALL: [Self; 4] =
        [Self::KaliDark, Self::OgFlipper, Self::FlipperMono, Self::CatppuccinMocha];

    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::OgFlipper,
            2 => Self::FlipperMono,
            3 => Self::CatppuccinMocha,
            _ => Self::KaliDark,
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "kali" | "kali-dark" | "kali_dark" | "dark" => Some(Self::KaliDark),
            "og" | "og-flipper" | "og_flipper" | "orange" | "flipper-zero" => Some(Self::OgFlipper),
            "mono" | "light" | "flipper-mono" | "flipper_mono" | "paper" => Some(Self::FlipperMono),
            "catppuccin" | "catppuccin-mocha" | "catppuccin_mocha" | "mocha" => {
                Some(Self::CatppuccinMocha)
            }
            _ => None,
        }
    }

    pub const fn slug(self) -> &'static str {
        match self {
            Self::KaliDark => "kali-dark",
            Self::OgFlipper => "og-flipper",
            Self::FlipperMono => "flipper-mono",
            Self::CatppuccinMocha => "catppuccin-mocha",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::KaliDark => "Kali Dark",
            Self::OgFlipper => "OG Flipper",
            Self::FlipperMono => "Flipper Mono",
            Self::CatppuccinMocha => "Catppuccin Mocha",
        }
    }

    pub const fn palette(self) -> Palette {
        match self {
            Self::KaliDark => palette::DEFAULT,
            Self::OgFlipper => palette::OG_FLIPPER,
            Self::FlipperMono => palette::FLIPPER_MONO,
            Self::CatppuccinMocha => palette::CATPPUCCIN_MOCHA,
        }
    }

    pub const fn step(self, right: bool) -> Self {
        let n = Self::ALL.len();
        let idx = self as usize;
        let next = if right { (idx + 1) % n } else { (idx + n - 1) % n };
        Self::ALL[next]
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

/// Load the saved theme from disk (or `FLIPCTL_THEME` env override) and cache it.
pub fn load() -> ThemeChoice {
    if let Ok(env_val) = std::env::var("FLIPCTL_THEME") {
        if let Some(choice) = ThemeChoice::parse(&env_val) {
            CURRENT.store(choice as u8, Ordering::Relaxed);
            return choice;
        }
    }
    if let Some(text) = crate::xdg::read_pref("theme") {
        if let Some(choice) = ThemeChoice::parse(&text) {
            CURRENT.store(choice as u8, Ordering::Relaxed);
            return choice;
        }
    }
    if let Ok(text) = std::fs::read_to_string(crate::xdg::czctl_runtime_dir().join("theme")) {
        if let Some(choice) = ThemeChoice::parse(&text) {
            CURRENT.store(choice as u8, Ordering::Relaxed);
            return choice;
        }
    }
    ThemeChoice::from_u8(CURRENT.load(Ordering::Relaxed))
}

/// Current cached theme in this process.
pub fn current() -> ThemeChoice {
    ThemeChoice::from_u8(CURRENT.load(Ordering::Relaxed))
}

/// Set active theme in memory without writing to disk (for `--png --theme ...` & tests).
pub fn set_ephemeral(choice: ThemeChoice) {
    CURRENT.store(choice as u8, Ordering::Relaxed);
}

/// Persist `choice` to disk and update the in-process cache.
pub fn save(choice: ThemeChoice) {
    CURRENT.store(choice as u8, Ordering::Relaxed);
    let body = format!("{}\n", choice.slug());
    if crate::xdg::write_pref("theme", &body).is_err() {
        let _ = std::fs::write(crate::xdg::czctl_runtime_dir().join("theme"), &body);
    }
}

/// Step to the previous/next theme, persist it, and return the new choice.
pub fn step_and_save(right: bool) -> ThemeChoice {
    let next = current().step(right);
    save(next);
    next
}

///Formatted `< Theme >` status string for menu rows.
pub fn status_text() -> String {
    format!("< {} >", current().label())
}

/// Active canvas ground and primary ink as `Gray8` RGB565 (for QR codes & `sway.conf`).
pub fn ground_and_ink() -> (Gray8, Gray8) {
    let p = current().palette();
    (
        Gray8::from_rgb(p.white.0, p.white.1, p.white.2),
        Gray8::from_rgb(p.black.0, p.black.1, p.black.2),
    )
}

#[cfg(test)]
mod tests {
    use super::ThemeChoice;

    #[test]
    fn every_theme_round_trips_through_its_slug_and_index() {
        for (i, choice) in ThemeChoice::ALL.iter().enumerate() {
            assert_eq!(*choice as usize, i, "{choice:?} sits at its index in ALL");
            assert_eq!(ThemeChoice::from_u8(i as u8), *choice);
            assert_eq!(ThemeChoice::parse(choice.slug()), Some(*choice));
            let shouted = format!(" {}\n", choice.slug().to_uppercase());
            assert_eq!(ThemeChoice::parse(&shouted), Some(*choice));
        }
        assert_eq!(ThemeChoice::from_u8(ThemeChoice::ALL.len() as u8), ThemeChoice::KaliDark);
        assert_eq!(ThemeChoice::parse("nonsense"), None);
    }

    #[test]
    fn catppuccin_mocha_answers_to_its_aliases() {
        for raw in ["catppuccin", "catppuccin-mocha", "catppuccin_mocha", "mocha", "Mocha\n"] {
            assert_eq!(ThemeChoice::parse(raw), Some(ThemeChoice::CatppuccinMocha), "{raw:?}");
        }
        assert_eq!(ThemeChoice::CatppuccinMocha.slug(), "catppuccin-mocha");
        assert_eq!(ThemeChoice::CatppuccinMocha.label(), "Catppuccin Mocha");
    }

    #[test]
    fn stepping_visits_every_theme_both_ways() {
        let all = ThemeChoice::ALL;
        for (i, choice) in all.iter().enumerate() {
            let next = all[(i + 1) % all.len()];
            assert_eq!(choice.step(true), next);
            assert_eq!(next.step(false), *choice);
        }
        let mut at = ThemeChoice::KaliDark;
        for _ in 0..all.len() {
            at = at.step(true);
        }
        assert_eq!(at, ThemeChoice::KaliDark);
    }

    #[test]
    fn every_theme_has_its_own_palette() {
        for (i, a) in ThemeChoice::ALL.iter().enumerate() {
            for b in &ThemeChoice::ALL[i + 1..] {
                assert_ne!(a.palette(), b.palette(), "{a:?} and {b:?} share a palette");
            }
        }
        assert_eq!(ThemeChoice::KaliDark.palette(), crate::theme::palette::DEFAULT);
    }
}
