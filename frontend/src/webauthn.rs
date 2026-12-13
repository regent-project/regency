//! D53: the browser side of security keys and passkeys, through the
//! WebAuthn JSON forms (`PublicKeyCredential.parse*FromJSON`, `toJSON()`),
//! the same JSON api reads and writes.

use js_sys::wasm_bindgen::{JsCast, JsValue};
use js_sys::{Function, JSON, Object, Promise, Reflect};
use wasm_bindgen_futures::JsFuture;

#[derive(Clone, Copy)]
pub enum Ceremony {
    Register,
    SignIn,
}

impl Ceremony {
    fn parser(self) -> &'static str {
        match self {
            Ceremony::Register => "parseCreationOptionsFromJSON",
            Ceremony::SignIn => "parseRequestOptionsFromJSON",
        }
    }

    fn method(self) -> &'static str {
        match self {
            Ceremony::Register => "create",
            Ceremony::SignIn => "get",
        }
    }
}

fn get(target: &JsValue, key: &str) -> Result<JsValue, String> {
    Reflect::get(target, &JsValue::from_str(key)).map_err(describe)
}

fn function(target: &JsValue, key: &str) -> Result<Function, String> {
    get(target, key)?
        .dyn_into::<Function>()
        .map_err(|_| format!("this browser has no {key}: update it to use security keys"))
}

fn describe(error: JsValue) -> String {
    let name = Reflect::get(&error, &JsValue::from_str("name"))
        .ok()
        .and_then(|n| n.as_string())
        .unwrap_or_default();
    match name.as_str() {
        "NotAllowedError" => "cancelled, or the key took too long".to_string(),
        "InvalidStateError" => "this key is already registered".to_string(),
        "SecurityError" => {
            "this address is not one of the WebAuthn origins set in Settings".to_string()
        }
        _ => Reflect::get(&error, &JsValue::from_str("message"))
            .ok()
            .and_then(|m| m.as_string())
            .or_else(|| error.as_string())
            .unwrap_or_else(|| "the security key did not answer".to_string()),
    }
}

/// Run a ceremony with api's options (`{"publicKey": …}`); the
/// credential's JSON for api.
pub async fn run(ceremony: Ceremony, options: &str) -> Result<String, String> {
    let window: JsValue = web_sys::window().ok_or("no window")?.into();
    let class = get(&window, "PublicKeyCredential")?;
    if class.is_undefined() {
        return Err("this browser does not support security keys".to_string());
    }
    let parse = function(&class, ceremony.parser())?;
    let options = JSON::parse(options).map_err(describe)?;
    let public_key = parse
        .call1(&class, &get(&options, "publicKey")?)
        .map_err(describe)?;
    let argument = Object::new();
    Reflect::set(&argument, &JsValue::from_str("publicKey"), &public_key).map_err(describe)?;
    let credentials = get(&get(&window, "navigator")?, "credentials")?;
    let promise = function(&credentials, ceremony.method())?
        .call1(&credentials, &argument)
        .map_err(describe)?
        .dyn_into::<Promise>()
        .map_err(|_| "the browser did not start the ceremony".to_string())?;
    let credential = JsFuture::from(promise).await.map_err(describe)?;
    if credential.is_null() || credential.is_undefined() {
        return Err("cancelled".to_string());
    }
    let json = function(&credential, "toJSON")?
        .call0(&credential)
        .map_err(describe)?;
    JSON::stringify(&json)
        .map_err(describe)?
        .as_string()
        .ok_or_else(|| "unreadable credential".to_string())
}
