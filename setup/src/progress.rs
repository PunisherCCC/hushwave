//! Progress from Windows Installer's messages.
//!
//! The installer reports ticks in "progress" messages (four numbered fields)
//! and, for some actions, one tick step per "action data" message; see "Parsing
//! Windows Installer Messages" in its documentation. An installation runs
//! through two counts: first the script is planned, then it is executed.

use crate::text::t;

/// Share of the bar for the planning count.
const PLANNING: f32 = 0.12;
/// The bar never reaches the end before the installer says it is done.
const ALMOST: f32 = 0.99;

/// Tracks the overall progress, 0..1.
#[derive(Debug, Default)]
pub struct Progress {
    total: i64,
    done: i64,
    forward: bool,
    planning: bool,
    /// Counts started so far.
    counts: u32,
    /// Ticks per action-data message; 0 = the action reports by itself.
    per_item: i64,
    shown: f32,
    undoing: bool,
}

/// Fields 1 to 4 of a progress message such as "1: 0 2: 500 3: 0 4: 1".
fn fields(message: &str) -> [i64; 4] {
    let mut out = [0i64; 4];
    let mut words = message.split_whitespace();
    while let Some(w) = words.next() {
        let Some(i) = w.strip_suffix(':').and_then(|n| n.parse::<usize>().ok()) else {
            continue;
        };
        if let (1..=4, Some(v)) = (i, words.next().and_then(|v| v.parse().ok())) {
            out[i - 1] = v;
        }
    }
    out
}

impl Progress {
    pub fn new() -> Self {
        Self::default()
    }

    /// Overall progress, 0..1; never goes backwards.
    pub fn value(&self) -> f32 {
        self.shown
    }

    /// A failed installation is being undone.
    pub fn undoing(&self) -> bool {
        self.undoing
    }

    /// Handle a progress message.
    pub fn message(&mut self, text: &str) {
        let f = fields(text);
        match f[0] {
            0 => {
                self.total = f[1].max(0);
                self.forward = f[2] == 0;
                self.planning = f[3] == 1;
                self.done = if self.forward { 0 } else { self.total };
                self.per_item = 0;
                self.counts += 1;
                self.undoing |= !self.forward && self.counts > 1;
            }
            1 => self.per_item = if f[2] == 1 { f[1] } else { 0 },
            2 => self.advance(f[1]),
            3 => self.total += f[1],
            _ => {}
        }
        self.update();
    }

    /// Handle an action-data message.
    pub fn item(&mut self) {
        self.advance(self.per_item);
        self.update();
    }

    fn advance(&mut self, ticks: i64) {
        self.done += if self.forward { ticks } else { -ticks };
    }

    fn update(&mut self) {
        if self.total <= 0 || self.undoing {
            return;
        }
        let part = (self.done as f32 / self.total as f32).clamp(0.0, 1.0);
        let part = if self.forward { part } else { 1.0 - part };
        let overall = if self.planning {
            PLANNING * part
        } else {
            PLANNING + (ALMOST - PLANNING) * part
        };
        self.shown = self.shown.max(overall);
    }
}

/// What to tell the user while `action` runs; `None` keeps the last text.
pub fn describe(action: &str, removing: bool) -> Option<&'static str> {
    Some(match action {
        "InstallInitialize" | "CostFinalize" | "InstallValidate" => {
            if removing {
                t("Closing Hushwave", "بستن هاش‌ویو")
            } else {
                t("Getting ready", "آماده‌سازی")
            }
        }
        "RemoveExistingProducts" => t("Replacing the older version", "جایگزینی نسخه قبلی"),
        "InstallFiles" => t("Copying files", "کپی کردن فایل‌ها"),
        "CreateShortcuts" => t("Adding shortcuts", "ساختن میان‌برها"),
        "InstallDriver" => t("Setting up Hushwave Mic", "راه‌اندازی Hushwave Mic"),
        "UninstallDriver" => t("Removing Hushwave Mic", "حذف Hushwave Mic"),
        "RemoveFiles" if removing => t("Removing files", "حذف فایل‌ها"),
        "RemoveShortcuts" if removing => t("Removing shortcuts", "حذف میان‌برها"),
        "Rollback" => t("Undoing the changes", "برگرداندن تغییرات"),
        _ => return None,
    })
}

/// The action's name in an action-start message:
/// "Action 17:31:40: InstallFiles. Copying new files".
pub fn action_name(message: &str) -> Option<&str> {
    let rest = message.strip_prefix("Action ").unwrap_or(message);
    let rest = rest.split_once(": ").map_or(rest, |(_, r)| r);
    let name = rest.split('.').next()?.trim();
    (!name.is_empty() && !name.contains(' ')).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_fields() {
        assert_eq!(fields("1: 0 2: 500 3: 0 4: 1 "), [0, 500, 0, 1]);
        assert_eq!(fields("1: 2 2: 25 "), [2, 25, 0, 0]);
        assert_eq!(fields("nonsense"), [0; 4]);
    }

    #[test]
    fn installation_runs_from_zero_to_almost_one() {
        let mut p = Progress::new();
        p.message("1: 0 2: 100 3: 0 4: 1");
        p.message("1: 2 2: 100");
        assert!((p.value() - PLANNING).abs() < 1e-6);
        p.message("1: 0 2: 1000 3: 0 4: 0");
        assert!((p.value() - PLANNING).abs() < 1e-6, "never jumps back");
        p.message("1: 1 2: 250 3: 1");
        p.item();
        p.item();
        let half = p.value();
        assert!((half - 0.555).abs() < 0.01, "{half}");
        p.message("1: 2 2: 9000");
        assert!((p.value() - ALMOST).abs() < 1e-6);
        assert!(!p.undoing());
    }

    #[test]
    fn rollback_is_noticed_and_freezes_the_bar() {
        let mut p = Progress::new();
        p.message("1: 0 2: 100 3: 0 4: 0");
        p.message("1: 2 2: 50");
        let before = p.value();
        p.message("1: 0 2: 100 3: 1 4: 0");
        p.message("1: 2 2: 50");
        assert!(p.undoing());
        assert_eq!(p.value(), before);
    }

    #[test]
    fn action_names() {
        let m = "Action 17:31:40: InstallFiles. Copying new files";
        assert_eq!(action_name(m), Some("InstallFiles"));
        assert_eq!(action_name("InstallFiles"), Some("InstallFiles"));
        assert_eq!(action_name(""), None);
        assert_eq!(describe("InstallFiles", false), Some("Copying files"));
        assert_eq!(describe("RemoveFiles", false), None);
    }
}
