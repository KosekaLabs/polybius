//! Pictures in a type not every browser shows (an iPhone's HEIC sent from a computer, TIFF, BMP, an icon file): made
//! into a JPEG (a photo's HEIC) or a PNG (the others, which may hold transparency) on this device before they are
//! attached, when the browser can draw them (Safari draws HEIC and TIFF), so they show as pictures for everyone and
//! agents can read them. A browser that cannot draw one sends it as it is, a file to download.

use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::JsFuture;

/// What a picture of `name` and type `mime` becomes, if it is one to convert: its new type and its new ending.
pub fn converted_type(name: &str, mime: &str) -> Option<(&'static str, &'static str)> {
    let mime = mime.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    let ending = name.rsplit_once('.').map(|(_, ending)| ending.to_ascii_lowercase()).unwrap_or_default();
    let photo = ("image/jpeg", "jpg");
    let drawing = ("image/png", "png");
    match mime.as_str() {
        "image/heic" | "image/heif" | "image/heic-sequence" | "image/heif-sequence" => Some(photo),
        "image/tiff" | "image/bmp" | "image/x-ms-bmp" | "image/x-icon" | "image/vnd.microsoft.icon" => Some(drawing),
        // (A type the system does not know comes empty, or as plain bytes: the ending says.)
        "" | "application/octet-stream" => match ending.as_str() {
            "heic" | "heif" | "hif" => Some(photo),
            "tif" | "tiff" | "bmp" | "ico" => Some(drawing),
            _ => None,
        },
        _ => None,
    }
}

/// `name` with its ending in place of the one it had (or added).
fn renamed(name: &str, ending: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let stem = if stem.is_empty() { "picture" } else { stem };
    format!("{stem}.{ending}")
}

/// The picture converted, with its new name and type, or the file as it is if it needs none or the browser cannot draw
/// it. (Drawn as the browser shows it: a photo turned on its side by its orientation tag comes upright.)
pub async fn displayable(file: web_sys::File) -> (web_sys::Blob, String, String) {
    let (name, mime) = (file.name(), file.type_());
    let Some((to, ending)) = converted_type(&name, &mime) else { return (file.into(), name, mime) };
    match draw_as(&file, to).await {
        Ok(blob) => (blob, renamed(&name, ending), to.to_owned()),
        Err(_) => (file.into(), name, mime),
    }
}

async fn draw_as(file: &web_sys::File, to: &str) -> Result<web_sys::Blob, JsValue> {
    let document = web_sys::window().and_then(|w| w.document()).ok_or(JsValue::NULL)?;
    let url = web_sys::Url::create_object_url_with_blob(file)?;
    let image = web_sys::HtmlImageElement::new()?;
    let loaded = js_sys::Promise::new(&mut |resolve, reject| {
        image.set_onload(Some(&resolve));
        image.set_onerror(Some(&reject));
    });
    image.set_src(&url);
    let result = JsFuture::from(loaded).await;
    let _ = web_sys::Url::revoke_object_url(&url);
    result?;
    let (width, height) = (image.natural_width(), image.natural_height());
    if width == 0 || height == 0 {
        return Err(JsValue::NULL);
    }
    let canvas = document.create_element("canvas")?.dyn_into::<web_sys::HtmlCanvasElement>()?;
    canvas.set_width(width);
    canvas.set_height(height);
    let context = canvas.get_context("2d")?.ok_or(JsValue::NULL)?.dyn_into::<web_sys::CanvasRenderingContext2d>()?;
    context.draw_image_with_html_image_element(&image, 0.0, 0.0)?;
    let blob = js_sys::Promise::new(&mut |resolve, _| {
        let callback = Closure::once_into_js(move |blob: JsValue| {
            let _ = resolve.call1(&JsValue::NULL, &blob);
        });
        let _ = canvas.to_blob_with_type_and_encoder_options(callback.unchecked_ref(), to, &JsValue::from_f64(0.92));
    });
    // (A canvas too large for the device gives no picture: the file goes as it is.)
    JsFuture::from(blob).await?.dyn_into::<web_sys::Blob>()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_not_every_browser_shows_are_converted() {
        assert_eq!(converted_type("IMG_2714.HEIC", "image/heic"), Some(("image/jpeg", "jpg")));
        assert_eq!(converted_type("IMG_2714.heic", ""), Some(("image/jpeg", "jpg")));
        assert_eq!(converted_type("scan.tiff", "image/tiff"), Some(("image/png", "png")));
        assert_eq!(converted_type("old.bmp", "application/octet-stream"), Some(("image/png", "png")));
        // What every browser shows, and what is no picture, go as they are.
        for (name, mime) in [("a.png", "image/png"), ("a.jpg", "image/jpeg"), ("a.webp", "image/webp"), ("a.pdf", "")] {
            assert_eq!(converted_type(name, mime), None, "{name}");
        }
    }

    #[test]
    fn a_converted_picture_takes_its_new_ending() {
        assert_eq!(renamed("IMG_2714.HEIC", "jpg"), "IMG_2714.jpg");
        assert_eq!(renamed("photo.of.me.heic", "jpg"), "photo.of.me.jpg");
        assert_eq!(renamed("noending", "png"), "noending.png");
        assert_eq!(renamed(".heic", "jpg"), "picture.jpg");
    }
}
