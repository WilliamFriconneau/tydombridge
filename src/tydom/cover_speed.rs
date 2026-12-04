//! Slow cover moves. The X3D shutters accept `UP_SLOW` / `DOWN_SLOW` (declared
//! in their metadata), quieter than `UP` / `DOWN`. Only full moves can be slow:
//! a position order (e.g. 40 %) has no slow variant.
//!
//! COVER_SLOW = off (default) | down | all; COVER_SLOW_ONLY = comma-separated
//! cover names (empty = every cover). Never applied while there is smoke: the
//! fire reflex wants the covers open as fast as possible.

use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlowMode {
    Off,
    Down,
    All,
}

pub struct CoverSpeed {
    pub mode: SlowMode,
    pub only: Vec<String>,
}

impl CoverSpeed {
    pub fn parse(mode: &str, only: &str) -> Self {
        let mode = match mode.trim().to_ascii_lowercase().as_str() {
            "down" => SlowMode::Down,
            "all" | "both" => SlowMode::All,
            _ => SlowMode::Off,
        };
        let only = only.split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect();
        Self { mode, only }
    }

    fn applies_to(&self, cover_name: &str) -> bool {
        self.only.is_empty() || self.only.iter().any(|n| n == &cover_name.trim().to_lowercase())
    }

    /// The positionCmd to send for a full move order ("UP" / "DOWN" / "STOP").
    pub fn command<'a>(&self, cover_name: &str, payload: &'a str) -> &'a str {
        if !self.applies_to(cover_name) {
            return payload;
        }
        match (self.mode, payload) {
            (SlowMode::Down | SlowMode::All, "DOWN") => "DOWN_SLOW",
            (SlowMode::All, "UP") => "UP_SLOW",
            _ => payload,
        }
    }

    /// A position order that is really a full move, sent as a slow command:
    /// 0 → DOWN_SLOW, 100 → UP_SLOW (mode "all"). None = send the position.
    pub fn position_as_command(&self, cover_name: &str, position: u32) -> Option<&'static str> {
        if !self.applies_to(cover_name) {
            return None;
        }
        match (self.mode, position) {
            (SlowMode::Down | SlowMode::All, 0) => Some("DOWN_SLOW"),
            (SlowMode::All, 100) => Some("UP_SLOW"),
            _ => None,
        }
    }
}

pub fn config() -> &'static CoverSpeed {
    static C: OnceLock<CoverSpeed> = OnceLock::new();
    C.get_or_init(|| CoverSpeed::parse(
        &std::env::var("COVER_SLOW").unwrap_or_default(),
        &std::env::var("COVER_SLOW_ONLY").unwrap_or_default(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn down_mode_slows_only_closing() {
        let c = CoverSpeed::parse("down", "");
        assert_eq!(c.command("Living", "DOWN"), "DOWN_SLOW");
        assert_eq!(c.command("Living", "UP"), "UP");
        assert_eq!(c.command("Living", "STOP"), "STOP");
        assert_eq!(c.position_as_command("Living", 0), Some("DOWN_SLOW"));
        assert_eq!(c.position_as_command("Living", 100), None);
        assert_eq!(c.position_as_command("Living", 40), None);
    }

    #[test]
    fn all_mode_and_name_filter() {
        let c = CoverSpeed::parse("all", "Bedroom A, bedroom b");
        assert_eq!(c.command("bedroom a", "UP"), "UP_SLOW");
        assert_eq!(c.command("Bedroom B", "DOWN"), "DOWN_SLOW");
        assert_eq!(c.command("Living", "DOWN"), "DOWN", "not in the list");
        assert_eq!(c.position_as_command("Bedroom B", 100), Some("UP_SLOW"));
    }

    #[test]
    fn off_by_default() {
        let c = CoverSpeed::parse("", "");
        assert_eq!(c.command("Living", "DOWN"), "DOWN");
        assert_eq!(c.position_as_command("Living", 0), None);
    }
}
