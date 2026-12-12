//! gRPC-Web client of api (D14, D17) and the session token.

use tonic::Request;
use tonic_web_wasm_client::Client;

pub mod api {
    tonic::include_proto!("regency.v1");
}

pub type Regency = api::regency_client::RegencyClient<Client>;

const TOKEN_KEY: &str = "regency.token";

pub fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

pub fn saved_token() -> Option<String> {
    storage()?.get_item(TOKEN_KEY).ok().flatten()
}

pub fn save_token(token: Option<&str>) {
    if let Some(storage) = storage() {
        let _ = match token {
            Some(token) => storage.set_item(TOKEN_KEY, token),
            None => storage.remove_item(TOKEN_KEY),
        };
    }
}

/// Backend URL from `<meta name="regency-api">`, else this origin.
pub fn api_url() -> String {
    let document = web_sys::window().and_then(|w| w.document());
    let configured = document
        .as_ref()
        .and_then(|d| d.query_selector("meta[name=regency-api]").ok().flatten())
        .and_then(|e| e.get_attribute("content"))
        .filter(|c| !c.trim().is_empty());
    configured.unwrap_or_else(|| {
        web_sys::window()
            .and_then(|w| w.location().origin().ok())
            .unwrap_or_default()
    })
}

pub fn client() -> Regency {
    api::regency_client::RegencyClient::new(Client::new(api_url()))
}

/// A request carrying the session token.
pub fn authed<T>(message: T, token: &str) -> Request<T> {
    let mut request = Request::new(message);
    if let Ok(value) = format!("Bearer {token}").parse() {
        request.metadata_mut().insert("authorization", value);
    }
    // D44: the change reference goes with every request; api keeps it with
    // the commands that change something
    let ticket = leptos::prelude::GetUntracked::get_untracked(&ticket());
    if !ticket.is_empty()
        && let Ok(value) = ticket.parse()
    {
        request.metadata_mut().insert("regency-ticket", value);
    }
    request
}

const TICKET_KEY: &str = "regency.ticket";

thread_local! {
    static TICKET: std::cell::Cell<Option<leptos::prelude::RwSignal<String>>> =
        const { std::cell::Cell::new(None) };
}

/// D44: the change reference (e.g. a change number) of this tab, kept until
/// the tab closes (sessionStorage). Printable ASCII only (a request header).
pub fn ticket() -> leptos::prelude::RwSignal<String> {
    use leptos::prelude::*;
    if let Some(signal) = TICKET.get() {
        return signal;
    }
    let saved = web_sys::window()
        .and_then(|w| w.session_storage().ok().flatten())
        .and_then(|s| s.get_item(TICKET_KEY).ok().flatten())
        .unwrap_or_default();
    let signal = RwSignal::new(saved);
    TICKET.set(Some(signal));
    signal
}

pub fn set_ticket(text: &str) {
    use leptos::prelude::*;
    let text: String = text
        .trim()
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(200)
        .collect();
    if let Some(storage) = web_sys::window().and_then(|w| w.session_storage().ok().flatten()) {
        let _ = if text.is_empty() {
            storage.remove_item(TICKET_KEY)
        } else {
            storage.set_item(TICKET_KEY, &text)
        };
    }
    ticket().set(text);
}

/// A client-chosen command id (D10), unique enough for retries.
pub fn command_id(kind: &str) -> String {
    format!(
        "ui-{kind}-{}-{:08x}",
        js_sys::Date::now() as u64,
        (js_sys::Math::random() * u32::MAX as f64) as u32
    )
}

/// `"2026-11-04 10:05:00"` from Unix milliseconds, in the browser's time
/// zone, or `"2026-11-04 09:05:00 UTC"` when the user prefers UTC (D36).
pub fn format_ms(ms: i64) -> String {
    if ms <= 0 {
        return "—".to_string();
    }
    let date = js_sys::Date::new(&wasm_bindgen_value(ms as f64));
    let pad = |v: u32| format!("{v:02}");
    if crate::prefs::utc() {
        return format!(
            "{}-{}-{} {}:{}:{} UTC",
            date.get_utc_full_year(),
            pad(date.get_utc_month() + 1),
            pad(date.get_utc_date()),
            pad(date.get_utc_hours()),
            pad(date.get_utc_minutes()),
            pad(date.get_utc_seconds())
        );
    }
    format!(
        "{}-{}-{} {}:{}:{}",
        date.get_full_year(),
        pad(date.get_month() + 1),
        pad(date.get_date()),
        pad(date.get_hours()),
        pad(date.get_minutes()),
        pad(date.get_seconds())
    )
}

fn wasm_bindgen_value(v: f64) -> js_sys::wasm_bindgen::JsValue {
    js_sys::wasm_bindgen::JsValue::from_f64(v)
}
