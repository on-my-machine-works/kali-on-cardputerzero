//! What the state file of `cz-tunnel` says.

use std::fs;
use std::path::Path;

use serde_json::Value;

#[derive(Debug, PartialEq)]
pub enum Tunnel {
    /// The shared traffic goes through it, with this text for the user.
    Router(String),
    /// The kill-switch blocks the shared traffic.
    Held,
    Other,
}

pub fn read(path: &Path) -> Tunnel {
    let state = fs::read(path)
        .ok()
        .and_then(|text| serde_json::from_slice(&text).ok());
    parse(&state.unwrap_or_default())
}

fn parse(state: &Value) -> Tunnel {
    let text = |key: &str| state.get(key)?.as_str().filter(|text| !text.is_empty());
    let is_active = state.get("active").and_then(Value::as_bool) == Some(true);
    if is_active && text("scene") == Some("travel-router") {
        let name = text("profile").or(text("upstream")).unwrap_or("tunnel");
        let badge = text("badge").unwrap_or("GW");
        return Tunnel::Router(format!("Tunneled ({name}) [{badge}]"));
    }
    if text("status") == Some("killswitch-hold") {
        return Tunnel::Held;
    }
    Tunnel::Other
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_active_travel_router_carries_the_shared_traffic() {
        let of = |text: &str| parse(&serde_json::from_str(text).unwrap_or_default());
        let router = |text: &str| Tunnel::Router(text.into());
        for (text, want) in [
            (
                r#"{"active": true, "scene": "travel-router", "profile": "wg", "badge": "GW"}"#,
                router("Tunneled (wg) [GW]"),
            ),
            (
                r#"{"active": true, "scene": "travel-router", "profile": "", "upstream": "u:1"}"#,
                router("Tunneled (u:1) [GW]"),
            ),
            (
                r#"{"active": true, "scene": "travel-router"}"#,
                router("Tunneled (tunnel) [GW]"),
            ),
            (r#"{"active": true, "scene": "shield"}"#, Tunnel::Other),
            (
                r#"{"active": false, "scene": "travel-router"}"#,
                Tunnel::Other,
            ),
            (
                r#"{"active": false, "status": "killswitch-hold"}"#,
                Tunnel::Held,
            ),
            (r#"[1]"#, Tunnel::Other),
            (r#"{"active": tr"#, Tunnel::Other),
            ("", Tunnel::Other),
        ] {
            assert_eq!(of(text), want, "{text}");
        }
    }
}
