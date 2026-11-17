//! What tells one of a person's devices from another, whichever browser is used on it. Each browser keeps an id of
//! its own, so Safari and Polybius added to the home screen on one iPhone are two browsers, and the home-screen app
//! removed and added again is a third. Their signature is the same: what the browser says of the device itself and not
//! of itself, from its user agent and its client hints (the kind of device the page says, its system, a model when one
//! is said) and, for a computer, its screen as the page measures it. A browser new to Polybius whose signature matches
//! one of the person's devices is taken as that device (see `devices::seen`).
//!
//! Two phones of one person that look alike would be taken as one: people seldom carry two iPhones, and the person
//! splits them apart in the settings. Two computers that look alike are more common (two Macs, a laptop and a desktop
//! on one system), so a computer matches only when its system and its screen (its size in points and its pixel ratio)
//! both agree; a page that says no screen (from before) never matches one.

use polybius_protocol::Device;

/// A device's system, as its browser says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    Ios,
    AndroidPhone,
    AndroidTablet,
    ChromeOs,
    MacOs,
    Windows,
    Linux,
}

impl Family {
    fn as_str(self) -> &'static str {
        match self {
            Family::Ios => "ios",
            Family::AndroidPhone => "android",
            Family::AndroidTablet => "android-tablet",
            Family::ChromeOs => "chromeos",
            Family::MacOs => "macos",
            Family::Windows => "windows",
            Family::Linux => "linux",
        }
    }

    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "ios" => Family::Ios,
            "android" => Family::AndroidPhone,
            "android-tablet" => Family::AndroidTablet,
            "chromeos" => Family::ChromeOs,
            "macos" => Family::MacOs,
            "windows" => Family::Windows,
            "linux" => Family::Linux,
            _ => return None,
        })
    }
}

/// The client hints a connection's request carries, when its browser sends them (Chromium's): its platform
/// (`Sec-CH-UA-Platform`) and its model (`Sec-CH-UA-Model`, an Android phone's).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hints {
    pub platform: Option<String>,
    pub model: Option<String>,
}

impl Hints {
    /// The hints in a request's headers (each a quoted string; empty ones are none).
    pub fn of(headers: &axum::http::HeaderMap) -> Self {
        let hint = |name: &str| {
            let value = headers.get(name)?.to_str().ok()?.trim().trim_matches('"').trim();
            (!value.is_empty()).then(|| value.to_owned())
        };
        Self { platform: hint("sec-ch-ua-platform"), model: hint("sec-ch-ua-model") }
    }
}

/// A device's signature: its kind (as the page says it), its system, its model (an iPhone or an iPad; an Android
/// phone's when its browser says it, else none) and, for a computer, its screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub kind: Device,
    pub family: Family,
    pub model: String,
    pub screen: String,
}

/// The longest model kept.
const MODEL_AT_MOST: usize = 40;

impl Signature {
    /// What a connection says of its device: the kind the page says, the browser's user agent and client hints, the name
    /// the page guessed (an iPad asks for the desktop site, as a Mac would, and only the page tells it apart, by its
    /// touch screen) and the screen it measured. None when the system cannot be told.
    pub fn read(kind: Device, agent: &str, hints: &Hints, guessed: &str, screen: Option<&str>) -> Option<Self> {
        let platform = hints.platform.as_deref().unwrap_or_default();
        let (family, model) = if agent.contains("iPhone") || agent.contains("iPod") {
            (Family::Ios, "iPhone".to_owned())
        } else if agent.contains("iPad") || guessed == "iPad" {
            (Family::Ios, "iPad".to_owned())
        } else if agent.contains("Android") || platform == "Android" {
            let model = hints.model.as_deref().map(model_of).filter(|m| !m.is_empty()).unwrap_or_else(|| android_model(agent));
            let family = if agent.contains("Mobile") || guessed == "Android phone" {
                Family::AndroidPhone
            } else {
                Family::AndroidTablet
            };
            (family, model)
        } else if agent.contains("CrOS") || platform == "Chrome OS" {
            (Family::ChromeOs, String::new())
        } else if agent.contains("Macintosh") || agent.contains("Mac OS X") || platform == "macOS" {
            (Family::MacOs, String::new())
        } else if agent.contains("Windows") || platform == "Windows" {
            (Family::Windows, String::new())
        } else if agent.contains("Linux") || platform == "Linux" {
            (Family::Linux, String::new())
        } else {
            return None;
        };
        let screen = if kind == Device::Phone { String::new() } else { screen.and_then(screen_of).unwrap_or_default() };
        Some(Self { kind, family, model, screen })
    }

    /// What a device kept from before signatures says of itself: its kind and the name its page guessed, if it still
    /// has it. Only a phone's name says enough (`iPhone`, `iPad`, `Android phone`, `Android tablet`); a computer's
    /// never matches, its screen being unknown.
    pub fn of_record(kind: Device, name: &str) -> Option<Self> {
        let (family, model) = match name {
            "iPhone" => (Family::Ios, "iPhone"),
            "iPad" => (Family::Ios, "iPad"),
            "Android phone" => (Family::AndroidPhone, ""),
            "Android tablet" => (Family::AndroidTablet, ""),
            _ => return None,
        };
        (kind == Device::Phone).then(|| Self { kind, family, model: model.to_owned(), screen: String::new() })
    }

    /// The signature as it is kept: `kind|system|model|screen`.
    pub fn text(&self) -> String {
        format!("{}|{}|{}|{}", self.kind.as_str(), self.family.as_str(), self.model, self.screen)
    }

    /// A signature as it was kept, if it is one.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('|');
        let (kind, family, model, screen) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() || !Device::ALL.iter().any(|k| k.as_str() == kind) {
            return None;
        }
        Some(Self {
            kind: Device::named(Some(kind)),
            family: Family::named(family)?,
            model: model.to_owned(),
            screen: screen.to_owned(),
        })
    }

    /// Whether two signatures are one device: of one kind and one system, and then, for a phone, of one model (an
    /// Android phone whose model one browser does not say matches any of that system), for a computer, of one screen.
    pub fn same_device(&self, other: &Self) -> bool {
        if self.kind != other.kind || self.family != other.family {
            return false;
        }
        match self.kind {
            Device::Phone => {
                let android = matches!(self.family, Family::AndroidPhone | Family::AndroidTablet);
                self.model == other.model || (android && (self.model.is_empty() || other.model.is_empty()))
            }
            Device::Laptop | Device::Desktop => !self.screen.is_empty() && self.screen == other.screen,
        }
    }
}

/// A model as kept: its letters, digits, spaces and `-`, at most `MODEL_AT_MOST`, in capitals (a browser's `SAMSUNG
/// SM-S918B` and the hint's `SM-S918B` are one), without a maker's prefix.
fn model_of(raw: &str) -> String {
    let kept: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ' || *c == '-')
        .take(MODEL_AT_MOST)
        .collect::<String>()
        .to_ascii_uppercase();
    let kept = kept.trim();
    kept.strip_prefix("SAMSUNG ").unwrap_or(kept).trim().to_owned()
}

/// An Android phone's model, from its user agent (`Linux; Android 14; Pixel 8 Build/…`), if it says one: today's
/// browsers mostly say `K` in its place, or nothing (Firefox), which is none.
fn android_model(agent: &str) -> String {
    let Some(inside) = agent.split_once('(').and_then(|(_, rest)| rest.split_once(')')).map(|(inside, _)| inside) else {
        return String::new();
    };
    let parts: Vec<&str> = inside.split(';').map(str::trim).collect();
    let Some(after) = parts.iter().position(|p| p.starts_with("Android")).and_then(|at| parts.get(at + 1)) else {
        return String::new();
    };
    let token = after.split(" Build/").next().unwrap_or_default().trim();
    if token.is_empty() || token == "K" || token == "Mobile" || token == "Tablet" || token == "wv" || token.starts_with("rv:") {
        return String::new();
    }
    model_of(token)
}

/// A screen as a page says it (`1470x956@2`: its width and height in points, its pixel ratio), as kept: the longer
/// side first (a turned screen is the same), the ratio to two decimals. None if it is not one.
fn screen_of(raw: &str) -> Option<String> {
    let (size, ratio) = raw.split_once('@')?;
    let (width, height) = size.split_once('x')?;
    let (width, height): (u32, u32) = (width.parse().ok()?, height.parse().ok()?);
    let ratio: f64 = ratio.parse().ok()?;
    let fits = |n: u32| (100..=20_000).contains(&n);
    if !fits(width) || !fits(height) || !(0.25..=10.0).contains(&ratio) {
        return None;
    }
    Some(format!("{}x{}@{ratio:.2}", width.max(height), width.min(height)))
}

/// Which browser a user agent is (`safari`, `chrome`, `firefox`, `edge`, `opera`, `samsung`), or `app` when the page
/// says it runs added to the home screen; empty when it cannot be told.
pub fn browser_of(agent: &str, app: bool) -> &'static str {
    if app {
        "app"
    } else if agent.contains("EdgiOS") || agent.contains("EdgA/") || agent.contains("Edg/") {
        "edge"
    } else if agent.contains("OPR/") || agent.contains("OPiOS") {
        "opera"
    } else if agent.contains("SamsungBrowser") {
        "samsung"
    } else if agent.contains("FxiOS") || agent.contains("Firefox/") {
        "firefox"
    } else if agent.contains("CriOS") || agent.contains("Chrome/") || agent.contains("Chromium/") {
        "chrome"
    } else if agent.contains("Safari/") {
        "safari"
    } else if agent.contains("iPhone") || agent.contains("iPad") {
        // (Polybius added to the home screen, on an iPhone from before pages said so: no `Safari/` in it.)
        "app"
    } else {
        ""
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAFARI: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) \
                          Version/18.1 Mobile/15E148 Safari/604.1";
    const HOME_SCREEN: &str =
        "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Mobile/15E148";
    const CHROME_IOS: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 18_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) \
                              CriOS/131.0.6778.73 Mobile/15E148 Safari/604.1";
    const IPAD: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.1 \
                        Safari/605.1.15";
    const CHROME_ANDROID: &str = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) \
                                  Chrome/131.0.0.0 Mobile Safari/537.36";
    const SAMSUNG: &str = "Mozilla/5.0 (Linux; Android 14; SAMSUNG SM-S918B) AppleWebKit/537.36 (KHTML, like Gecko) \
                           SamsungBrowser/26.0 Chrome/122.0.0.0 Mobile Safari/537.36";
    const FIREFOX_ANDROID: &str = "Mozilla/5.0 (Android 14; Mobile; rv:132.0) Gecko/132.0 Firefox/132.0";
    const PIXEL_OLD: &str = "Mozilla/5.0 (Linux; Android 13; Pixel 7 Build/TQ3A.230805.001) AppleWebKit/537.36 (KHTML, like \
                             Gecko) Chrome/116.0.0.0 Mobile Safari/537.36";
    const SAFARI_MAC: &str = IPAD;
    const CHROME_MAC: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) \
                              Chrome/131.0.0.0 Safari/537.36";
    const FIREFOX_MAC: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:132.0) Gecko/20100101 Firefox/132.0";
    const EDGE_WINDOWS: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
                                Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";

    fn phone(agent: &str, guessed: &str) -> Signature {
        Signature::read(Device::Phone, agent, &Hints::default(), guessed, Some("402x874@3")).unwrap()
    }

    fn computer(agent: &str, screen: Option<&str>) -> Signature {
        Signature::read(Device::Laptop, agent, &Hints::default(), "Mac", screen).unwrap()
    }

    #[test]
    fn the_browsers_of_one_phone_are_one_device() {
        // Safari, the home-screen app and Chrome on one iPhone.
        let (safari, app, chrome) = (phone(SAFARI, "iPhone"), phone(HOME_SCREEN, "iPhone"), phone(CHROME_IOS, "iPhone"));
        assert!(safari.same_device(&app) && app.same_device(&chrome) && chrome.same_device(&safari));
        assert_eq!(safari.text(), "phone|ios|iPhone|");
        // An iPad (which says it is a Mac; its page tells it apart) is another device; so is a Mac.
        let ipad = phone(IPAD, "iPad");
        assert_eq!((ipad.family, ipad.model.as_str()), (Family::Ios, "iPad"));
        assert!(!ipad.same_device(&safari));
        assert!(!computer(SAFARI_MAC, Some("1470x956@2")).same_device(&ipad));
        // Android: Chrome says no model, Samsung's browser one, Firefox none: one phone (people seldom carry two).
        let (chrome, samsung, firefox) =
            (phone(CHROME_ANDROID, "Android phone"), phone(SAMSUNG, "Android phone"), phone(FIREFOX_ANDROID, "Android phone"));
        assert_eq!(samsung.model, "SM-S918B");
        assert!(chrome.same_device(&samsung) && samsung.same_device(&firefox) && firefox.same_device(&chrome));
        // Two models said are two phones; the hint and the user agent say the same model alike.
        assert_eq!(phone(PIXEL_OLD, "Android phone").model, "PIXEL 7");
        assert!(!phone(PIXEL_OLD, "Android phone").same_device(&samsung));
        let hinted = Hints { platform: Some("Android".into()), model: Some("SM-S918B".into()) };
        let with_hint = Signature::read(Device::Phone, CHROME_ANDROID, &hinted, "Android phone", None).unwrap();
        assert_eq!(with_hint.model, "SM-S918B");
        assert!(with_hint.same_device(&samsung) && !with_hint.same_device(&phone(PIXEL_OLD, "Android phone")));
        // A phone is never a computer, nor an Android tablet an Android phone.
        let tablet =
            Signature::read(Device::Phone, &CHROME_ANDROID.replace(" Mobile", ""), &Hints::default(), "Android tablet", None);
        assert!(!tablet.unwrap().same_device(&chrome));
    }

    #[test]
    fn computers_match_only_on_their_system_and_screen() {
        // Safari, Chrome and Firefox on one Mac: one screen, one device (a turned or differently written screen too).
        let safari = computer(SAFARI_MAC, Some("1470x956@2"));
        let chrome = computer(CHROME_MAC, Some("956x1470@2.0"));
        let firefox = computer(FIREFOX_MAC, Some("1470x956@2"));
        assert_eq!(safari.text(), "laptop|macos||1470x956@2.00");
        assert!(safari.same_device(&chrome) && chrome.same_device(&firefox));
        // Another Mac's screen, a Windows PC with the same screen, or no screen said (a page from before): never.
        assert!(!safari.same_device(&computer(CHROME_MAC, Some("1512x982@2"))));
        assert!(!safari.same_device(&computer(EDGE_WINDOWS, Some("1470x956@2"))));
        assert!(!computer(CHROME_MAC, None).same_device(&computer(SAFARI_MAC, None)));
        // A screen that is not one is none.
        for bad in ["1470x956", "axb@2", "1470x956@0", "99x956@2", "1470x956@nan", "1470x956@2@3"] {
            assert_eq!(computer(CHROME_MAC, Some(bad)).screen, "", "{bad}");
        }
        // A desktop said by its page is not a laptop.
        let desktop = Signature::read(Device::Desktop, CHROME_MAC, &Hints::default(), "Mac", Some("1470x956@2")).unwrap();
        assert!(!desktop.same_device(&safari));
    }

    #[test]
    fn signatures_are_kept_and_read_back() {
        for sig in [phone(SAFARI, "iPhone"), phone(SAMSUNG, "Android phone"), computer(CHROME_MAC, Some("1470x956@2"))] {
            assert_eq!(Signature::parse(&sig.text()), Some(sig));
        }
        for bad in ["", "phone|ios|iPhone", "watch|ios|iPhone|", "phone|beos||", "phone|ios|iPhone||"] {
            assert_eq!(Signature::parse(bad), None, "{bad}");
        }
        // A system that cannot be told: none.
        assert_eq!(Signature::read(Device::Laptop, "curl/8.0", &Hints::default(), "Laptop", None), None);
        // Client hints alone say the system.
        let hinted = Hints { platform: Some("Windows".into()), model: None };
        assert_eq!(Signature::read(Device::Laptop, "Mozilla/5.0", &hinted, "Laptop", None).unwrap().family, Family::Windows);
        // A record from before, by its guessed name: a phone's only.
        assert!(Signature::of_record(Device::Phone, "iPhone").unwrap().same_device(&phone(HOME_SCREEN, "iPhone")));
        assert!(Signature::of_record(Device::Phone, "Android phone").unwrap().same_device(&phone(SAMSUNG, "Android phone")));
        assert_eq!(Signature::of_record(Device::Phone, "Ada's phone"), None);
        assert_eq!(Signature::of_record(Device::Laptop, "Mac"), None);
    }

    #[test]
    fn which_browser() {
        assert_eq!(browser_of(SAFARI, false), "safari");
        assert_eq!(browser_of(HOME_SCREEN, false), "app");
        assert_eq!(browser_of(SAFARI, true), "app");
        assert_eq!(browser_of(CHROME_IOS, false), "chrome");
        assert_eq!(browser_of(SAMSUNG, false), "samsung");
        assert_eq!(browser_of(FIREFOX_ANDROID, false), "firefox");
        assert_eq!(browser_of(FIREFOX_MAC, false), "firefox");
        assert_eq!(browser_of(CHROME_MAC, false), "chrome");
        assert_eq!(browser_of(SAFARI_MAC, false), "safari");
        assert_eq!(browser_of(EDGE_WINDOWS, false), "edge");
        assert_eq!(browser_of("curl/8.0", false), "");
    }
}
