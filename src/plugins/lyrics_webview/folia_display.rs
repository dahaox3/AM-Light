//! Visual settings for the local Folia bundle. Each WebView2 session has a
//! disposable profile and a new origin. Persist only typed display options.
//! The bridge is installed before the visualizer's module runs.
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Mutex, OnceLock};

const SCRIPT: &str = include_str!("folia_presentation.js");
const SCHEMA: &str = include_str!("folia_schema.json");
const MAIN: &str = "local-folia-display-2";
const MAX_BYTES: usize = 32 * 1024;

fn schema() -> &'static Value {
    static FIELDS: OnceLock<Value> = OnceLock::new();
    FIELDS.get_or_init(|| serde_json::from_str(SCHEMA).expect("valid bundled Folia schema"))
}

fn choice(x: &Value, allowed: &[Value]) -> bool {
    allowed
        .iter()
        .any(|v| v == x || matches!((v.as_f64(), x.as_f64()), (Some(a), Some(b)) if a == b))
}

// Walk the schema, never the untrusted keys. No free strings, URLs, HTML,
// track metadata, cached lyrics, credentials or arbitrary browser storage.
fn clean(v: &Value, rule: &Value) -> Option<Value> {
    let allow = match rule {
        Value::String(s) if s == "bool" => v.is_boolean(),
        Value::String(s) if s == "color" => {
            let hex = v.as_str()?.strip_prefix('#')?;
            hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())
        }
        Value::Array(items) => match &items[..] {
            [lo, hi] if lo.is_number() && hi.is_number() => {
                (lo.as_f64()?..=hi.as_f64()?).contains(&v.as_f64()?)
            }
            [Value::Array(options)] => {
                let items = v.as_array()?;
                if items.len() > options.len() || items.iter().any(|i| !choice(i, options)) {
                    return None;
                }
                return Some(Value::Array(
                    options
                        .iter()
                        .filter(|o| items.contains(o))
                        .cloned()
                        .collect(),
                ));
            }
            _ => choice(v, items),
        },
        Value::Object(map) => {
            let input = v.as_object()?;
            let fields: serde_json::Map<_, _> = map
                .iter()
                .filter_map(|(k, r)| Some((k.clone(), clean(input.get(k)?, r)?)))
                .collect();
            return (!fields.is_empty()).then_some(Value::Object(fields));
        }
        _ => false,
    };
    allow.then(|| v.clone())
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
pub struct FoliaDisplay(BTreeMap<String, String>);

impl FoliaDisplay {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The native opening may borrow cover colours only for a background
    /// that actually uses them. Read just the validated fields, borrowing
    /// their strings. Nothing is written back to Folia's saved preferences.
    pub(crate) fn opening_uses_cover(&self) -> bool {
        #[derive(Default, Deserialize)]
        #[serde(default, rename_all = "camelCase")]
        struct Options<'a> {
            background: Option<bool>,
            bg: &'a str,
            cover_color: bool,
        }
        #[derive(Deserialize)]
        struct Main<'a> {
            mode: &'a str,
            #[serde(borrow, default)]
            opts: Options<'a>,
        }
        let Some(raw) = self.0.get(MAIN) else {
            return true; // Folia defaults to Classic with a Latent background.
        };
        let Ok(Main { mode, opts }) = serde_json::from_str::<Main<'_>>(raw) else {
            return false;
        };
        if opts.background == Some(false) {
            return false;
        }
        let tuning = |key: &str| {
            self.0.get(key).and_then(|s| serde_json::from_str::<Value>(s).ok()).unwrap_or_default()
        };
        // These styles own their backdrop unless explicitly set to share it.
        match mode {
            "still" | "metaphor" | "machi" | "tune" => return false,
            "miro" if tuning("miro_tuning")["transparent"] != true => return false,
            "nebbia" if tuning("nebbia_tuning")["behind"] != "backdrop" => return false,
            _ => {}
        }
        match opts.bg {
            "" | "latent" => true,
            "common" => opts.cover_color && self.0.get("background_opacity")
                .and_then(|s| s.parse::<f32>().ok()).is_none_or(|v| v < 1.0),
            "monet" => tuning("monet_background_tuning")["backgroundSource"] != "uploaded-global",
            "nomand" => tuning("nomand_background_tuning")["imageSource"] != "uploaded-global",
            _ => false, // Sora and unknown modes do not imply a cover.
        }
    }

    fn checked(raw: &Value) -> Option<Self> {
        let values = raw.as_object()?;
        let mut out = BTreeMap::new();
        let mut bytes = 0;
        for (key, rule) in schema().as_object()? {
            let Some(s) = values.get(key).and_then(Value::as_str) else {
                continue;
            };
            bytes += s.len();
            if bytes > MAX_BYTES {
                return None;
            }
            let Some(value) = serde_json::from_str::<Value>(s)
                .ok()
                .and_then(|v| clean(&v, rule))
            else {
                continue;
            };
            if key == MAIN && value.get("mode").is_none() {
                return None;
            }
            out.insert(key.clone(), value.to_string());
        }
        out.contains_key(MAIN).then_some(Self(out))
    }

    fn script(&self) -> String {
        let json = serde_json::to_string(self).unwrap_or_else(|_| "{}".to_owned());
        let escaped = json
            .replace('<', "\\u003c")
            .replace('>', "\\u003e")
            .replace('&', "\\u0026")
            .replace('\u{2028}', "\\u2028")
            .replace('\u{2029}', "\\u2029");
        SCRIPT
            .replace("__AM_FOLIA_PREFS__", &escaped)
            .replace("__AM_FOLIA_SCHEMA__", SCHEMA)
    }
}

impl<'de> Deserialize<'de> for FoliaDisplay {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // An invalid visual preference must never invalidate the player's other settings.
        Ok(Self::checked(&Value::deserialize(deserializer)?).unwrap_or_default())
    }
}

/// Owned by one mounted local Folia session only. A late message from a
/// retired controller cannot write the next controller's settings.
pub(super) struct Presentation {
    initial: FoliaDisplay,
    enabled: AtomicBool,
    dirty: AtomicBool,
    pending: Mutex<Option<FoliaDisplay>>,
    // This preference also exists in Folia versions predating the display script.
    // 0 means no change, 1 means off, 2 means on.
    handwriting: AtomicU8,
}

impl Presentation {
    pub(super) fn new(initial: &FoliaDisplay) -> Self {
        Self {
            initial: initial.clone(),
            enabled: AtomicBool::new(false),
            dirty: AtomicBool::new(false),
            pending: Mutex::default(),
            handwriting: AtomicU8::new(0),
        }
    }

    pub(super) fn receive_handwriting(&self, enabled: bool) -> bool {
        let value = 1 + u8::from(enabled);
        self.handwriting.swap(value, Ordering::AcqRel) != value
    }

    pub(super) fn take_handwriting(&self) -> Option<bool> {
        if self.handwriting.load(Ordering::Acquire) == 0 {
            return None;
        }
        match self.handwriting.swap(0, Ordering::AcqRel) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }

    pub(super) fn script_for(&self, html: &str) -> Option<String> {
        // Keep the regular ready handshake for older and synthetic stages.
        if !html.contains("/*am-folia-assets-v1*/") || !html.contains(MAIN) {
            return None;
        }
        let script = self.initial.script();
        self.enabled.store(true, Ordering::Release);
        Some(script)
    }

    pub(super) fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub(super) fn receive(&self, message: &Value) -> bool {
        if !self.enabled()
            || message.get("cmd").and_then(Value::as_str) != Some("folia_preferences")
        {
            return false;
        }
        let Some(display) = message.get("values").and_then(FoliaDisplay::checked) else {
            return false;
        };
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        if pending.as_ref() == Some(&display) {
            return false;
        }
        *pending = Some(display);
        self.dirty.store(true, Ordering::Release);
        true
    }

    pub(super) fn take(&self) -> Option<FoliaDisplay> {
        if !self.dirty.load(Ordering::Acquire) {
            return None;
        }
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        self.dirty.store(false, Ordering::Release);
        pending.take()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{inject_stage_scripts, StageSignals};
    use super::*;
    use serde_json::json;

    fn fixture(mode: &str) -> Value {
        json!({
            (MAIN): json!({"mode":mode, "sub":"both", "offset":-75, "scale":1.1,
                   "opts":{"quality":"native", "harmony":false}}).to_string(),
            "classic_tuning":json!({"wordSpacing":1.25,"avoidOverlap":true}).to_string(),
            "nebbia_tuning":json!({"scenery":[],"render":{"scale":"global"}}).to_string(),
        })
    }

    #[test]
    fn folia_display_opening_respects_shared_background_and_saved_sources() {
        let opening = |mode: &str, opts: Value, mut raw: Value| {
            raw[MAIN] = json!({"mode": mode, "opts": opts}).to_string().into();
            let display = FoliaDisplay::checked(&raw).unwrap();
            let saved = display.clone();
            let show = display.opening_uses_cover();
            assert_eq!(display, saved);
            show
        };
        assert!(FoliaDisplay::default().opening_uses_cover());
        assert!(opening("partita", json!({"static":true}), json!({})));
        for mode in schema()[MAIN]["mode"].as_array().unwrap() {
            assert!(!opening(mode.as_str().unwrap(), json!({"background":false}), json!({})));
        }
        for mode in ["still", "metaphor", "machi", "tune", "miro", "nebbia"] {
            assert!(!opening(mode, json!({}), json!({})));
        }
        assert!(opening("miro", json!({}), json!({"miro_tuning":r#"{"transparent":true}"#})));
        assert!(opening("nebbia", json!({}), json!({"nebbia_tuning":r#"{"behind":"backdrop"}"#})));
        assert!(!opening("classic", json!({"bg":"sora"}), json!({})));
        assert!(!opening("classic", json!({"bg":"common"}), json!({})));
        let common = json!({"bg":"common", "coverColor":true});
        assert!(opening("classic", common.clone(), json!({})));
        assert!(!opening("classic", common, json!({"background_opacity":"1"})));
        assert!(!opening("classic", json!({"bg":"monet"}), json!({
            "monet_background_tuning": r#"{"backgroundSource":"uploaded-global"}"#
        })));
        assert!(!opening("classic", json!({"bg":"nomand"}), json!({
            "nomand_background_tuning": r#"{"imageSource":"uploaded-global"}"#
        })));
    }

    #[test]
    fn folia_display_all_modes_roundtrip_through_validated_storage() {
        let modes = schema()[MAIN]["mode"].as_array().unwrap();
        assert!(modes.len() >= 20);
        assert_eq!(SCRIPT.matches("__AM_FOLIA_PREFS__").count(), 1);
        assert_eq!(SCRIPT.matches("__AM_FOLIA_SCHEMA__").count(), 1);
        for mode in modes {
            let values = fixture(mode.as_str().unwrap());
            let display = FoliaDisplay::checked(&values).unwrap();
            assert_eq!(serde_json::to_value(&display).unwrap(), values);
            assert_eq!(
                serde_json::from_value::<FoliaDisplay>(values).unwrap(),
                display
            );
            let page = inject_stage_scripts(
                "<html><head></head><body><script type=module>boot()</script></body></html>",
                "test",
                false,
                Some(&display.script()),
            );
            assert!(!page.contains("__AM_FOLIA_"));
            assert!(page.find(MAIN).unwrap() < page.find("boot()").unwrap());
            assert_eq!(page.matches("</script>").count(), 3);
        }
    }

    #[test]
    fn folia_display_never_persists_untrusted_keys_or_bad_shapes() {
        let mut values = fixture("tilt");
        let main = json!({"mode":"tilt","offset":8000,"opts":{"preset":"original","background":0,
            "theme":{"name":"</script>","primaryColor":"#ffbb88","fontWeight":541},"cover":"data:secret"},
            "__proto__":{"secret":true},"song":"foo"});
        values[MAIN] = Value::String(main.to_string());
        values["unknown"] = json!("secret");
        values["classic_tuning"] = json!(r#"{"handwriting":true,"wordSpacing":9}"#);
        values["nebbia_tuning"] = json!(r#"{"scenery":["spot","unknown"],"render":{"scale":1.5}}"#);
        let settings = FoliaDisplay::checked(&values).unwrap();
        assert_eq!(settings.0.len(), 2);
        assert_eq!(
            serde_json::from_str::<Value>(&settings.0[MAIN]).unwrap(),
            json!({"mode":"tilt","opts":{"theme":{"primaryColor":"#ffbb88"}}})
        );
        assert_eq!(
            serde_json::from_str::<Value>(&settings.0["nebbia_tuning"]).unwrap(),
            json!({"render":{"scale":1.5}})
        );
        assert!(FoliaDisplay::checked(&fixture("bad")).is_none());
        values[MAIN] = json!(" ".repeat(MAX_BYTES + 1));
        assert!(FoliaDisplay::checked(&values).is_none());
        assert!(serde_json::from_value::<FoliaDisplay>(json!([]))
            .unwrap()
            .is_empty());
    }

    #[test]
    fn folia_display_session_gate_coalesces_and_never_leaks_to_the_next_session() {
        let s = StageSignals::default();
        let msg = |mode| json!({"cmd":"folia_preferences","values":fixture(mode)}).to_string();
        assert!(!s.receive_display(&msg("still")));
        assert!(super::super::parse_command_json(&msg("still")).is_none());
        let p = s
            .folia
            .get_or_init(|| Presentation::new(&FoliaDisplay::default()));
        assert!(p.script_for("<html></html>").is_none());
        assert!(!s.receive_display(&msg("monet")));
        assert!(p
            .script_for("/*am-folia-assets-v1*/local-folia-display-2")
            .is_some());
        assert!(!s.presented(false));
        assert!(s.presented(true));
        assert!(!s.presented(true));
        assert!(s.receive_display(&msg("tilt")));
        assert!(s.receive_display(&msg("still")));
        assert!(!s.receive_display(&msg("still")));
        assert!(!s.receive_display(&msg("arbitrary")));
        assert_eq!(p.take(), FoliaDisplay::checked(&fixture("still")));
        assert!(p.take().is_none());
        let other = StageSignals::default();
        assert!(!other.presented(true));
        assert!(other.presented(false));
        assert!(s.receive_display(&msg("nebbia")));
        assert!(!other.receive_display(&msg("nebbia")));
        assert!(other.folia.get().is_none());
    }
}
