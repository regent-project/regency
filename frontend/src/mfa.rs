//! D37: two-factor authentication on the Profile page (TOTP app + recovery
//! codes) and the QR code of its enrollment.

use std::fmt::Write as _;

use leptos::prelude::*;
use leptos::task::spawn_local;

use crate::Session;
use crate::client::api;
use crate::client::{authed, client, command_id};
use crate::ux;

/// An `otpauth://` URI as an SVG QR code (black on white, 4-module margin).
pub fn qr_svg(text: &str) -> Option<String> {
    let qr = qrcodegen::QrCode::encode_text(text, qrcodegen::QrCodeEcc::Medium).ok()?;
    let border = 4;
    let size = qr.size();
    let mut path = String::new();
    for y in 0..size {
        for x in 0..size {
            if qr.get_module(x, y) {
                let _ = write!(path, "M{},{}h1v1h-1z", x + border, y + border);
            }
        }
    }
    let side = size + 2 * border;
    Some(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {side} {side}" shape-rendering="crispEdges"><rect width="{side}" height="{side}" fill="#fff"/><path d="{path}" fill="#000"/></svg>"##
    ))
}

/// The secret in groups of four, easier to type.
fn grouped(secret: &str) -> String {
    secret
        .as_bytes()
        .chunks(4)
        .map(|chunk| String::from_utf8_lossy(chunk).into_owned())
        .collect::<Vec<_>>()
        .join(" ")
}

#[derive(Clone)]
enum Step {
    Idle,
    Enrolling(api::BeginMfaEnrollmentResponse),
    /// New recovery codes, shown once.
    Codes(Vec<String>),
    Regenerate,
    Disable,
    /// D53
    AddKey,
    RemoveKey(api::SecurityKeyInfo),
}

#[component]
pub fn TwoFactorCard(
    enabled: bool,
    codes_left: u32,
    /// D53: an authenticator app is set up (`enabled` may come from keys).
    totp: bool,
    keys: Vec<api::SecurityKeyInfo>,
    /// Security keys can be registered (WebAuthn settings made).
    webauthn: bool,
    reload: Callback<()>,
) -> impl IntoView {
    let session = expect_context::<Session>();
    let step = RwSignal::new(Step::Idle);
    let code = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let key_name = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let keys = StoredValue::new(keys);
    let reset_fields = move || {
        code.set(String::new());
        password.set(String::new());
        key_name.set(String::new());
    };
    let fail = move |status: tonic::Status| {
        session.check(&status);
        ux::toast_error(status.message().to_string());
    };

    let begin = move |_| {
        busy.set(true);
        spawn_local(async move {
            match client()
                .begin_mfa_enrollment(authed(api::BeginMfaEnrollmentRequest {}, &session.token()))
                .await
            {
                Ok(response) => {
                    reset_fields();
                    step.set(Step::Enrolling(response.into_inner()));
                }
                Err(status) => fail(status),
            }
            busy.set(false);
        });
    };
    let confirm = move |enrollment: String| {
        let request = api::ConfirmMfaEnrollmentRequest {
            command_id: command_id("mfa"),
            enrollment,
            code: code.get_untracked(),
            current_password: password.get_untracked(),
        };
        busy.set(true);
        spawn_local(async move {
            match client()
                .confirm_mfa_enrollment(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    reset_fields();
                    ux::toast("Two-factor authentication is on");
                    step.set(Step::Codes(response.into_inner().codes));
                }
                Err(status) => fail(status),
            }
            busy.set(false);
        });
    };
    let regenerate = move || {
        let request = api::RegenerateRecoveryCodesRequest {
            command_id: command_id("mfa"),
            current_password: password.get_untracked(),
        };
        busy.set(true);
        spawn_local(async move {
            match client()
                .regenerate_recovery_codes(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    reset_fields();
                    step.set(Step::Codes(response.into_inner().codes));
                }
                Err(status) => fail(status),
            }
            busy.set(false);
        });
    };
    let disable = move || {
        let request = api::DisableMfaRequest {
            command_id: command_id("mfa"),
            current_password: password.get_untracked(),
        };
        busy.set(true);
        spawn_local(async move {
            match client()
                .disable_mfa(authed(request, &session.token()))
                .await
            {
                Ok(_) => {
                    reset_fields();
                    ux::toast("Two-factor authentication is off");
                    step.set(Step::Idle);
                    reload.run(());
                }
                Err(status) => fail(status),
            }
            busy.set(false);
        });
    };

    let add_key = move || {
        busy.set(true);
        spawn_local(async move {
            let begun = match client()
                .begin_key_enrollment(authed(api::BeginKeyEnrollmentRequest {}, &session.token()))
                .await
            {
                Ok(response) => response.into_inner(),
                Err(status) => {
                    fail(status);
                    busy.set(false);
                    return;
                }
            };
            let credential =
                match crate::webauthn::run(crate::webauthn::Ceremony::Register, &begun.options)
                    .await
                {
                    Ok(credential) => credential,
                    Err(e) => {
                        ux::toast_error(format!("Security key: {e}"));
                        busy.set(false);
                        return;
                    }
                };
            let request = api::ConfirmKeyEnrollmentRequest {
                command_id: command_id("mfa"),
                enrollment: begun.enrollment,
                credential,
                name: key_name.get_untracked().trim().to_string(),
                current_password: password.get_untracked(),
            };
            match client()
                .confirm_key_enrollment(authed(request, &session.token()))
                .await
            {
                Ok(response) => {
                    reset_fields();
                    ux::toast("Security key added");
                    let codes = response.into_inner().codes;
                    if codes.is_empty() {
                        step.set(Step::Idle);
                        reload.run(());
                    } else {
                        step.set(Step::Codes(codes));
                    }
                }
                Err(status) => fail(status),
            }
            busy.set(false);
        });
    };
    let remove_key = move |id: String| {
        let request = api::RemoveSecurityKeyRequest {
            command_id: command_id("mfa"),
            id,
            current_password: password.get_untracked(),
        };
        busy.set(true);
        spawn_local(async move {
            match client()
                .remove_security_key(authed(request, &session.token()))
                .await
            {
                Ok(_) => {
                    reset_fields();
                    ux::toast("Security key removed");
                    step.set(Step::Idle);
                    reload.run(());
                }
                Err(status) => fail(status),
            }
            busy.set(false);
        });
    };
    let key_rows = move || {
        keys.get_value()
            .into_iter()
            .map(|key| {
                let used = if key.last_used > 0 {
                    format!("last used {}", crate::client::format_ms(key.last_used * 1000))
                } else {
                    "never used".to_string()
                };
                let added = format!("added {}", crate::client::format_ms(key.added_at * 1000));
                let target = key.clone();
                view! {
                    <li>
                        <b>{key.name.clone()}</b>
                        <span class="muted small">{format!(" {added}, {used}")}</span>
                        <button class="small danger" on:click=move |_| { reset_fields(); step.set(Step::RemoveKey(target.clone())); }>"Remove"</button>
                    </li>
                }
            })
            .collect_view()
    };

    let password_field = move || {
        view! {
            <label>"Current password"
                <input type="password" autocomplete="current-password" prop:value=move || password.get()
                    on:input=move |ev| password.set(event_target_value(&ev)) />
            </label>
        }
    };
    let cancel = move |_| {
        reset_fields();
        step.set(Step::Idle);
    };

    view! {
        <section class="card form">
            <h2>"Two-factor authentication"</h2>
            {move || match step.get() {
                Step::Idle if enabled => view! {
                    <p>
                        <span class="badge compliant">"On"</span>
                        " Signing in asks for a second factor. "
                        {format!("{codes_left} recovery code{} left.", if codes_left == 1 { "" } else { "s" })}
                    </p>
                    <h3>"Authenticator app"</h3>
                    {if totp {
                        view! {
                            <p class="muted">"Set up."</p>
                            <div class="toolbar">
                                <button class="danger" on:click=move |_| { reset_fields(); step.set(Step::Disable); }>"Remove"</button>
                            </div>
                        }.into_any()
                    } else {
                        view! {
                            <div class="toolbar">
                                <button disabled=move || busy.get() on:click=begin>"Set up"</button>
                            </div>
                        }.into_any()
                    }}
                    <h3>"Security keys and passkeys"</h3>
                    <ul class="key-list">{key_rows()}</ul>
                    {webauthn.then(|| view! {
                        <div class="toolbar">
                            <button on:click=move |_| { reset_fields(); step.set(Step::AddKey); }>"Add a security key"</button>
                        </div>
                    })}
                    <div class="toolbar">
                        <button on:click=move |_| { reset_fields(); step.set(Step::Regenerate); }>"New recovery codes"</button>
                    </div>
                }.into_any(),
                Step::Idle => view! {
                    <p class="muted">"Protect your account with a second factor on top of your password: a code from an authenticator app (Google Authenticator, Microsoft Authenticator, FreeOTP, 1Password, Bitwarden…) or a security key or passkey (YubiKey, Windows Hello, Touch ID, a phone)."</p>
                    <div class="toolbar">
                        <button class="primary" disabled=move || busy.get() on:click=begin>"Set up an authenticator app"</button>
                        {webauthn.then(|| view! {
                            <button on:click=move |_| { reset_fields(); step.set(Step::AddKey); }>"Add a security key"</button>
                        })}
                    </div>
                }.into_any(),
                Step::AddKey => view! {
                    <p class="muted">"Name the key, confirm with your password, then follow your browser's prompt (insert or touch the key, or use your device's lock)."</p>
                    <label>"Name"
                        <input placeholder="YubiKey 5, laptop passkey…" maxlength="64" prop:value=move || key_name.get()
                            on:input=move |ev| key_name.set(event_target_value(&ev)) />
                    </label>
                    {password_field()}
                    <div class="toolbar">
                        <button class="primary"
                            disabled=move || busy.get() || key_name.get().trim().is_empty() || password.get().is_empty()
                            on:click=move |_| add_key()>"Register the key"</button>
                        <button on:click=cancel>"Cancel"</button>
                    </div>
                }.into_any(),
                Step::RemoveKey(key) => {
                    let id = key.id.clone();
                    let last = keys.get_value().len() == 1 && !totp;
                    view! {
                        <p class="muted">{format!("Remove {}?", key.name)}
                            {last.then_some(" It is your last second factor: signing in will ask for your password only.")}</p>
                        {password_field()}
                        <div class="toolbar">
                            <button class="primary danger" disabled=move || busy.get() || password.get().is_empty()
                                on:click=move |_| remove_key(id.clone())>"Remove the key"</button>
                            <button on:click=cancel>"Cancel"</button>
                        </div>
                    }.into_any()
                }
                Step::Enrolling(enrollment) => {
                    let token = enrollment.enrollment.clone();
                    let qr = qr_svg(&enrollment.otpauth_uri).unwrap_or_default();
                    view! {
                        <ol class="mfa-steps">
                            <li>"Scan this QR code with your authenticator app, or type the key."
                                <div class="mfa-enroll">
                                    <div class="qr" inner_html=qr></div>
                                    <div>
                                        <span class="muted small">"Key (time-based)"</span>
                                        <code class="mfa-secret">{grouped(&enrollment.secret)}</code>
                                    </div>
                                </div>
                            </li>
                            <li>"Enter the 6-digit code the app shows, and your password."</li>
                        </ol>
                        <label>"Code"
                            <input autocomplete="one-time-code" inputmode="numeric" placeholder="123456"
                                prop:value=move || code.get() on:input=move |ev| code.set(event_target_value(&ev)) />
                        </label>
                        {password_field()}
                        <div class="toolbar">
                            <button class="primary"
                                disabled=move || busy.get() || code.get().trim().is_empty() || password.get().is_empty()
                                on:click=move |_| confirm(token.clone())>"Turn on"</button>
                            <button on:click=cancel>"Cancel"</button>
                        </div>
                    }.into_any()
                }
                Step::Codes(codes) => {
                    let text = codes.join("\n") + "\n";
                    let (copy, save) = (text.clone(), text);
                    view! {
                        <p><b>"Save these recovery codes now: they are shown only once."</b>
                            " Each one signs you in once if you lose your authenticator app."</p>
                        <ol class="recovery-codes">
                            {codes.into_iter().map(|c| view! { <li><code>{c}</code></li> }).collect_view()}
                        </ol>
                        <div class="toolbar">
                            <button on:click=move |_| ux::copy_text(&copy)>"Copy"</button>
                            <button on:click=move |_| ux::download("regency-recovery-codes.txt", "text/plain", &save)>"Download"</button>
                            <button class="primary" on:click=move |_| { step.set(Step::Idle); reload.run(()); }>"I saved them"</button>
                        </div>
                    }.into_any()
                }
                Step::Regenerate => view! {
                    <p class="muted">"New codes replace every unused one."</p>
                    {password_field()}
                    <div class="toolbar">
                        <button class="primary" disabled=move || busy.get() || password.get().is_empty()
                            on:click=move |_| regenerate()>"Get new codes"</button>
                        <button on:click=cancel>"Cancel"</button>
                    </div>
                }.into_any(),
                Step::Disable => view! {
                    <p class="muted">{if keys.get_value().is_empty() {
                        "Signing in will ask for your password only."
                    } else {
                        "Your security keys stay."
                    }}</p>
                    {password_field()}
                    <div class="toolbar">
                        <button class="primary danger" disabled=move || busy.get() || password.get().is_empty()
                            on:click=move |_| disable()>"Remove the authenticator app"</button>
                        <button on:click=cancel>"Cancel"</button>
                    </div>
                }.into_any(),
            }}
        </section>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_codes_are_svg_squares() {
        let svg = qr_svg("otpauth://totp/regency%3Aalice?secret=GEZDGNBVGY3TQOJQ&issuer=regency")
            .unwrap();
        assert!(svg.starts_with("<svg"));
        assert!(svg.contains("viewBox=\"0 0 "));
        assert!(svg.contains("h1v1h-1z"));
    }

    #[test]
    fn secrets_read_in_groups() {
        assert_eq!(grouped("ABCDEFGHIJ"), "ABCD EFGH IJ");
    }
}
