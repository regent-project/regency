//! The code editor (D64): CodeMirror 6 from the pinned bundle
//! `vendor/codemirror/codemirror.min.js` (built once by its `build.sh`,
//! never by the web client's build), loaded on first use. A plain textarea
//! stands in until it is loaded, and for good if it cannot be.

use js_sys::wasm_bindgen::closure::Closure;
use js_sys::wasm_bindgen::{JsCast, JsValue};
use js_sys::{Function, Promise, Reflect};
use leptos::prelude::*;
use leptos::task::spawn_local;
use wasm_bindgen_futures::JsFuture;

/// YAML holding regent-sdk types, as JSON: a tag (`!Ssh2 {…}`) reads as
/// serde's externally tagged form (`{"Ssh2": {…}}`, `"None"` for `!None`).
pub fn tagged_yaml(text: &str) -> Result<serde_json::Value, String> {
    let value: yaml_serde::Value = yaml_serde::from_str(text).map_err(|e| e.to_string())?;
    to_json(value)
}

fn to_json(value: yaml_serde::Value) -> Result<serde_json::Value, String> {
    use serde_json::{Map, Value};
    use yaml_serde::Value as Yaml;
    Ok(match value {
        Yaml::Tagged(tagged) => {
            let tag = tagged.tag.to_string().trim_start_matches('!').to_string();
            match to_json(tagged.value)? {
                Value::Null => Value::String(tag),
                content => Value::Object(Map::from_iter([(tag, content)])),
            }
        }
        Yaml::Mapping(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(key, value)| {
                    let key = match key {
                        Yaml::String(key) => key,
                        key => yaml_serde::to_string(&key)
                            .map_err(|e| e.to_string())?
                            .trim()
                            .to_string(),
                    };
                    Ok((key, to_json(value)?))
                })
                .collect::<Result<Map<_, _>, String>>()?,
        ),
        Yaml::Sequence(items) => {
            Value::Array(items.into_iter().map(to_json).collect::<Result<_, _>>()?)
        }
        scalar => serde_json::to_value(scalar).map_err(|e| e.to_string())?,
    })
}

const BUNDLE: &str = "/codemirror.min.js";
const BUNDLE_VERSION: &str = include_str!("../vendor/codemirror/codemirror.version");
const GLOBAL: &str = "RegencyCodeEditor";
/// The pending load, shared by every editor of the page.
const LOADING: &str = "__regencyCodeEditorLoading";

fn get(target: &JsValue, key: &str) -> Option<JsValue> {
    Reflect::get(target, &JsValue::from_str(key))
        .ok()
        .filter(|v| !v.is_undefined() && !v.is_null())
}

/// `window.RegencyCodeEditor`, loading the bundle the first time.
async fn editor_api() -> Option<JsValue> {
    let window: JsValue = web_sys::window()?.into();
    if let Some(api) = get(&window, GLOBAL) {
        return Some(api);
    }
    let pending = match get(&window, LOADING) {
        Some(pending) => pending.unchecked_into::<Promise>(),
        None => {
            let document = web_sys::window()?.document()?;
            let script = document.create_element("script").ok()?;
            let src = format!("{BUNDLE}?v={}", BUNDLE_VERSION.trim());
            script.set_attribute("src", &src).ok()?;
            let script_value: JsValue = script.clone().into();
            let promise = Promise::new(&mut |resolve, reject| {
                let _ = Reflect::set(&script_value, &"onload".into(), &resolve);
                let _ = Reflect::set(&script_value, &"onerror".into(), &reject);
            });
            let _ = Reflect::set(&window, &LOADING.into(), &promise);
            document.head()?.append_child(&script).ok()?;
            promise
        }
    };
    JsFuture::from(pending).await.ok()?;
    get(&window, GLOBAL)
}

fn call(handle: &JsValue, method: &str, argument: &JsValue) {
    if let Some(function) = get(handle, method).and_then(|f| f.dyn_into::<Function>().ok()) {
        let _ = function.call1(handle, argument);
    }
}

/// The syntax of a runbook script's interpreter (regent-sdk `Interpreter`).
pub fn language_of(interpreter: &str) -> &'static str {
    match interpreter {
        "Sh" => "sh",
        "Bash" => "bash",
        "Pwsh" => "pwsh",
        "PowerShell" => "powershell",
        "Python" => "python",
        _ => "text",
    }
}

#[component]
pub fn CodeEditor(
    #[prop(into)] value: Signal<String>,
    on_change: Callback<String>,
    /// `sh`, `bash`, `pwsh`, `powershell`, `python`, `yaml`, `json`, `toml`,
    /// `cedar`, else plain text.
    #[prop(into)]
    language: Signal<&'static str>,
    #[prop(into, optional)] read_only: Signal<bool>,
    #[prop(optional)] placeholder: &'static str,
    #[prop(optional)] label: &'static str,
    #[prop(optional)] title: &'static str,
    /// The book's page explaining it, linked next to the label.
    #[prop(optional)]
    docs: &'static str,
    /// Lines shown before it grows.
    #[prop(default = 8)]
    rows: u32,
) -> impl IntoView {
    let host = NodeRef::<leptos::html::Div>::new();
    let handle = StoredValue::new_local(None::<JsValue>);
    let ready = RwSignal::new(false);
    Effect::new(move |started: Option<bool>| {
        if started == Some(true) {
            return true;
        }
        let Some(parent) = host.get() else {
            return false;
        };
        spawn_local(async move {
            let Some(api) = editor_api().await else {
                return;
            };
            let Some(create) = get(&api, "create").and_then(|f| f.dyn_into::<Function>().ok())
            else {
                return;
            };
            // closed while the bundle loaded
            let (Some(text), Some(language), Some(read_only)) = (
                value.try_get_untracked(),
                language.try_get_untracked(),
                read_only.try_get_untracked(),
            ) else {
                return;
            };
            let changed = Closure::<dyn FnMut(String)>::new(move |text: String| {
                let _ = on_change.try_run(text);
            })
            .into_js_value();
            let arguments: js_sys::Array = [
                parent.into(),
                JsValue::from_str(&text),
                JsValue::from_str(language),
                JsValue::from_bool(read_only),
                changed,
                JsValue::from_str(placeholder),
                JsValue::from_str(label),
            ]
            .into_iter()
            .collect();
            if let Ok(created) = create.apply(&api, &arguments) {
                handle.set_value(Some(created));
                let _ = ready.try_set(true);
            }
        });
        true
    });
    Effect::new(move |_| {
        let text = value.get();
        if ready.get() {
            handle.with_value(|h| h.as_ref().map(|h| call(h, "setDoc", &text.into())));
        }
    });
    Effect::new(move |_| {
        let language = language.get();
        if ready.get() {
            handle.with_value(|h| h.as_ref().map(|h| call(h, "setLanguage", &language.into())));
        }
    });
    Effect::new(move |_| {
        let flag = read_only.get();
        if ready.get() {
            handle.with_value(|h| h.as_ref().map(|h| call(h, "setReadOnly", &flag.into())));
        }
    });
    on_cleanup(move || {
        handle.try_with_value(|h| h.as_ref().map(|h| call(h, "destroy", &JsValue::UNDEFINED)));
    });
    view! {
        <div class="code-field" title=title style=format!("--editor-min: {}em", f64::from(rows) * 1.6)>
            {(!label.is_empty()).then(|| view! { <span class="code-label">{label}
                {(!docs.is_empty()).then(|| view! { " " {crate::ux::docs_link(docs)} })}</span> })}
            <div class="code-editor" node_ref=host></div>
            <Show when=move || !ready.get()>
                <textarea class="code" rows=rows spellcheck="false" placeholder=placeholder aria-label=label
                    prop:readonly=move || read_only.get()
                    prop:value=move || value.get()
                    on:input=move |ev| on_change.run(event_target_value(&ev))></textarea>
            </Show>
        </div>
    }
}

/// Runs a colouring function of the bundle on an element once it is there.
fn colour(
    element: impl Fn() -> Option<web_sys::Element> + 'static,
    function: &'static str,
    language: &'static str,
) {
    Effect::new(move |_| {
        let Some(element) = element() else { return };
        spawn_local(async move {
            if let Some(function) = editor_api()
                .await
                .and_then(|api| get(&api, function))
                .and_then(|f| f.dyn_into::<Function>().ok())
            {
                let _ = function.call2(&JsValue::UNDEFINED, &element.into(), &language.into());
            }
        });
    });
}

/// Raw content that is only read, in the editor's colours.
#[component]
pub fn CodeView(
    #[prop(into)] text: String,
    /// As [`CodeEditor`]'s.
    language: &'static str,
) -> impl IntoView {
    let node = NodeRef::<leptos::html::Pre>::new();
    colour(move || node.get().map(Into::into), "highlight", language);
    view! { <pre class="code-view" node_ref=node>{text}</pre> }
}

/// The lines of a diff (`ux::labelled_diff`), in the editor's colours.
pub fn colour_diff(node: NodeRef<leptos::html::Pre>, language: &'static str) {
    colour(
        move || node.get().map(Into::into),
        "highlightDiff",
        language,
    );
}

/// The text of the file picked in a file input (`<input type="file">`).
pub async fn picked_text(input: &JsValue) -> Option<String> {
    let files = get(input, "files")?;
    let file = Reflect::get_u32(&files, 0)
        .ok()
        .filter(|f| !f.is_undefined())?;
    let text = get(&file, "text")?.dyn_into::<Function>().ok()?;
    let promise = text.call0(&file).ok()?.dyn_into::<Promise>().ok()?;
    JsFuture::from(promise).await.ok()?.as_string()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::tagged_yaml;

    #[test]
    fn tags_read_as_their_externally_tagged_form() {
        let host = tagged_yaml(
            "Id: login01\nEndpoint: login01.hpc.example.org\nConnection: !Ssh2\n  AuthMethod: !Key\n    Username: regency\n    Key:\n      SecRef: login01_key\n      Provider: files\n  HostKey: !Fingerprints\n    - SHA256:abc\n",
        )
        .unwrap();
        assert_eq!(
            host,
            json!({
                "Id": "login01",
                "Endpoint": "login01.hpc.example.org",
                "Connection": { "Ssh2": {
                    "AuthMethod": { "Key": {
                        "Username": "regency",
                        "Key": { "SecRef": "login01_key", "Provider": "files" }
                    } },
                    "HostKey": { "Fingerprints": ["SHA256:abc"] }
                } }
            })
        );
        assert_eq!(
            tagged_yaml("Become: !None\nPort: 22\nQuick: true").unwrap(),
            json!({ "Become": "None", "Port": 22, "Quick": true })
        );
        assert!(tagged_yaml("a: [").is_err());
    }
}
