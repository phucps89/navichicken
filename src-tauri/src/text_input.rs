//! macOS "smart" text substitutions in the webview's text fields.
//!
//! WKWebView applies the system's automatic text substitutions to typed
//! text: `'` becomes `‘`, `--` becomes `—`, user text replacements and
//! spelling autocorrection kick in. In SQL, filters, cell values and
//! connection settings that corrupts what the user typed.
//!
//! WebKit's UI process (this app) decides per process, once, on first use
//! (`TextCheckerMac.mm`): it reads `WebAutomatic…Enabled` from the app's
//! user defaults and, when a key is absent, falls back to `NSSpellChecker`,
//! i.e. the system-wide `NSAutomatic…Enabled` settings (on by default).
//! Writing both sets of keys as NO in the app's own defaults domain, before
//! the first webview exists, turns the substitutions off for this app only.

/// The user-defaults keys set to NO at start-up: the ones WebKit reads,
/// and the AppKit ones they fall back to (also used by native text views).
pub const SUBSTITUTION_DEFAULTS: [&str; 8] = [
    "WebAutomaticQuoteSubstitutionEnabled",
    "WebAutomaticDashSubstitutionEnabled",
    "WebAutomaticTextReplacementEnabled",
    "WebAutomaticSpellingCorrectionEnabled",
    "NSAutomaticQuoteSubstitutionEnabled",
    "NSAutomaticDashSubstitutionEnabled",
    "NSAutomaticTextReplacementEnabled",
    "NSAutomaticSpellingCorrectionEnabled",
];

/// Turns the substitutions off for this app (its own defaults domain).
/// Must run before the first webview is created.
#[cfg(target_os = "macos")]
pub fn disable_text_substitutions() {
    disable_in(&objc2_foundation::NSUserDefaults::standardUserDefaults());
}

#[cfg(target_os = "macos")]
fn disable_in(defaults: &objc2_foundation::NSUserDefaults) {
    for key in SUBSTITUTION_DEFAULTS {
        defaults.setBool_forKey(false, &objc2_foundation::NSString::from_str(key));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_quotes_dashes_replacement_and_correction_for_webkit_and_appkit() {
        for what in [
            "QuoteSubstitution",
            "DashSubstitution",
            "TextReplacement",
            "SpellingCorrection",
        ] {
            for prefix in ["WebAutomatic", "NSAutomatic"] {
                let key = format!("{prefix}{what}Enabled");
                assert!(SUBSTITUTION_DEFAULTS.contains(&key.as_str()), "{key}");
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn writes_every_key_as_no() {
        use objc2::AllocAnyThread;
        use objc2_foundation::{NSString, NSUserDefaults};

        // A test suite (emptied again), not this test binary's defaults.
        let suite = NSString::from_str("dev.navichicken.test.text-input");
        let defaults = NSUserDefaults::initWithSuiteName(NSUserDefaults::alloc(), Some(&suite))
            .expect("suite defaults");
        disable_in(&defaults);
        for key in SUBSTITUTION_DEFAULTS {
            let key = NSString::from_str(key);
            assert!(defaults.objectForKey(&key).is_some(), "{key} is set");
            assert!(!defaults.boolForKey(&key), "{key} is NO");
        }
        defaults.removePersistentDomainForName(&suite);
    }
}
