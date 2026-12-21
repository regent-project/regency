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

const BUNDLE: &str = "/codemirror.min.js";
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
            script.set_attribute("src", BUNDLE).ok()?;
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
    /// `sh`, `bash`, `pwsh`, `powershell`, `python`, `yaml`, else plain text.
    #[prop(into)]
    language: Signal<&'static str>,
    #[prop(into, optional)] read_only: Signal<bool>,
    #[prop(optional)] placeholder: &'static str,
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
            let changed = Closure::<dyn FnMut(String)>::new(move |text: String| {
                on_change.run(text);
            })
            .into_js_value();
            let arguments = js_sys::Array::of5(
                &parent.into(),
                &JsValue::from_str(&value.get_untracked()),
                &JsValue::from_str(language.get_untracked()),
                &JsValue::from_bool(read_only.get_untracked()),
                &changed,
            );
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
        handle.with_value(|h| h.as_ref().map(|h| call(h, "destroy", &JsValue::UNDEFINED)));
    });
    view! {
        <div class="code-editor" node_ref=host></div>
        <Show when=move || !ready.get()>
            <textarea class="yaml" rows="14" spellcheck="false" placeholder=placeholder
                prop:readonly=move || read_only.get()
                prop:value=move || value.get()
                on:input=move |ev| on_change.run(event_target_value(&ev))></textarea>
        </Show>
    }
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
