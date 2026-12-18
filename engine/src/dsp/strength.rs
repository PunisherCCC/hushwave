//! The user-selectable suppression strength.

/// User-selectable suppression strength.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Strength {
    /// Removes steady hum and fans; keeps the voice untouched.
    Light = 0,
    /// Default: strong reduction while keeping the voice natural.
    #[default]
    Balanced = 1,
    /// Removes almost everything that is not voice.
    Max = 2,
}

impl Strength {
    pub fn from_u8(v: u8) -> Strength {
        match v {
            0 => Strength::Light,
            2 => Strength::Max,
            _ => Strength::Balanced,
        }
    }

    /// Parse "light" / "balanced" / "max" (case-insensitive).
    pub fn parse(s: &str) -> Option<Strength> {
        match s.to_ascii_lowercase().as_str() {
            "light" => Some(Strength::Light),
            "balanced" => Some(Strength::Balanced),
            "max" => Some(Strength::Max),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Strength::Light => "light",
            Strength::Balanced => "balanced",
            Strength::Max => "max",
        }
    }

    /// Gain floor of the classic noise filter in dB.
    pub fn dsp_floor_db(self) -> f32 {
        match self {
            Strength::Light => -10.0,
            Strength::Balanced => -20.0,
            Strength::Max => -35.0,
        }
    }

    /// Strongest reduction of keyboard and mouse clicks, in dB.
    pub fn click_floor_db(self) -> f32 {
        match self {
            Strength::Light => -10.0,
            Strength::Balanced => -20.0,
            Strength::Max => -30.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_round_trip() {
        for s in [Strength::Light, Strength::Balanced, Strength::Max] {
            assert_eq!(Strength::parse(s.name()), Some(s));
            assert_eq!(Strength::from_u8(s as u8), s);
        }
        assert_eq!(Strength::parse("nope"), None);
    }
}
