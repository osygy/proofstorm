use leptos::prelude::*;

#[component]
pub fn ThemePicker() -> impl IntoView {
    let theme = crate::browser::saved("proofstorm.theme")
        .filter(|theme| matches!(theme.as_str(), "dark" | "light"))
        .unwrap_or_else(|| "system".into());
    view! {
        <select class="theme-picker" aria-label="Color theme" prop:value=theme on:change=move |event| {
            let theme = event_target_value(&event);
            if let Some(root) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.document_element()) {
                if theme == "system" { let _ = root.remove_attribute("data-theme"); }
                else { let _ = root.set_attribute("data-theme", &theme); }
            }
            let _ = crate::browser::save("proofstorm.theme", &theme);
        }><option value="system">"System theme"</option><option value="dark">"Dark"</option><option value="light">"Light"</option></select>
    }
}
