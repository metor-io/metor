//! The browser page a notebook is on.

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
