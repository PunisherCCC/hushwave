//! Naming rules for audio devices.

/// Names of virtual audio cables: what is played into one comes out of a
/// microphone that other apps can use.
const CABLES: [&str; 4] = [
    "vb-audio",
    "cable input",
    "cable output",
    "virtual audio cable",
];

/// True for both ends of a virtual audio cable.
pub fn is_cable(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    CABLES.iter().any(|c| name.contains(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cables_are_recognised_by_name() {
        assert!(is_cable("CABLE Input (VB-Audio Virtual Cable)"));
        assert!(is_cable("Line 1 (Virtual Audio Cable)"));
        assert!(!is_cable("Headphones (H510-PRO USB Gaming Headset)"));
    }
}
