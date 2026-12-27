//! The browser page a notebook is on.

use std::sync::Once;
use std::sync::atomic::{AtomicBool, Ordering};

use wasm_bindgen::prelude::Closure;
use wasm_bindgen::{JsCast, JsValue};

/// Makes a reload of the page, or a copy of its address, open the notebook called `name`.
pub fn set_notebook(name: Option<&str>) {
    let _ = replace_query(name);
}

fn replace_query(name: Option<&str>) -> Result<(), JsValue> {
    let window = web_sys::window().ok_or(JsValue::NULL)?;
    let query = web_sys::UrlSearchParams::new_with_str(&window.location().search()?)?;
    match name {
        Some(name) => query.set("notebook", name),
        None => query.delete("notebook"),
    }
    let url = format!("?{}", String::from(query.to_string()));
    window
        .history()?
        .replace_state_with_url(&JsValue::NULL, "", Some(&url))
}

/// Has the browser download `text` as the file `name`.
pub fn download(name: &str, text: &str) -> Result<(), JsValue> {
    let document = web_sys::window()
        .and_then(|window| window.document())
        .ok_or(JsValue::NULL)?;
    let link: web_sys::HtmlAnchorElement = document.create_element("a")?.dyn_into()?;
    let text = String::from(js_sys::encode_uri_component(text));
    link.set_href(&format!("data:text/x-python;charset=utf-8,{text}"));
    link.set_download(name);
    link.click();
    Ok(())
}

/// Has the browser ask before the page closes, while `warn` is set.
pub fn warn_before_closing(warn: bool) {
    static WARN: AtomicBool = AtomicBool::new(false);
    static LISTENS: Once = Once::new();
    WARN.store(warn, Ordering::Relaxed);
    LISTENS.call_once(|| {
        let ask = Closure::<dyn Fn(web_sys::Event)>::new(|event: web_sys::Event| {
            if WARN.load(Ordering::Relaxed) {
                event.prevent_default();
            }
        });
        if let Some(window) = web_sys::window() {
            let ask = ask.into_js_value();
            let _ = window.add_event_listener_with_callback("beforeunload", ask.unchecked_ref());
        }
    });
}

/// Whether nobody can see the page, as when another tab is in front.
pub fn is_hidden() -> bool {
    let document = web_sys::window().and_then(|window| window.document());
    document.is_some_and(|document| document.hidden())
}

/// Calls `then` when the page is hidden, shown or closed, and sends what it has to say at once: a
/// page that closes gets no other turn.
pub fn on_visibility(then: impl Fn() + 'static) {
    let then = move || {
        then();
        stellarator::web::turn_now();
    };
    let then = Closure::<dyn Fn()>::new(then).into_js_value();
    if let Some(document) = web_sys::window().and_then(|window| window.document()) {
        let then = then.unchecked_ref();
        let _ = document.add_event_listener_with_callback("visibilitychange", then);
    }
}
