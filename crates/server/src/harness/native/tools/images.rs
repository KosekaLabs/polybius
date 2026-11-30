//! Pictures, before they go into the conversation (a file read, a screenshot of the agents' browser, any tool's): no
//! larger than models take them. Anthropic's API refuses a picture over 5 MB, and scales down any whose longer side is
//! over 1568 pixels before its model sees it (so a larger one only costs more); others refuse larger ones still, or a
//! request too large in all. So a picture is made to fit (`fit`): its longer side 1568 pixels at most, its bytes under
//! what is 5 MB once in base64. A PNG or a JPEG is scaled down (with the `image` crate, which the server already builds
//! for the miniatures of PDFs, its PNG and JPEG alone), as a PNG if it has transparency and that fits, else as a JPEG; a
//! GIF or a WebP, which it does not read, goes as it is if it fits, and is refused with why if it does not (its size read
//! from its header).

use std::io::Cursor;

use base64::Engine;

use crate::harness::native::conversation::Image;

/// The longest side of a picture, in pixels.
pub const LONGEST: u32 = 1568;
/// The most bytes of a picture: 5 MB once in base64 (which writes three bytes as four).
pub const MOST_BYTES: usize = 5 * 1024 * 1024 / 4 * 3;

/// A picture made to fit (see the module), or why it cannot be shown.
pub fn fit(image: Image) -> Result<Image, String> {
    let engine = &base64::engine::general_purpose::STANDARD;
    let Ok(bytes) = engine.decode(image.data.as_bytes()) else {
        return Err("The picture could not be read (its data is not base64).".into());
    };
    let size = dimensions(&bytes);
    let fits = |w: u32, h: u32| w.max(h) <= LONGEST && bytes.len() <= MOST_BYTES;
    match size {
        Some((w, h)) if fits(w, h) => return Ok(image),
        _ => {}
    }
    let format = image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format().ok().and_then(|r| r.format());
    let readable = matches!(format, Some(image::ImageFormat::Png | image::ImageFormat::Jpeg));
    if !readable {
        let (w, h) = size.unwrap_or((0, 0));
        return Err(format!(
            "The picture ({}, {w}×{h} pixels, {} bytes) is larger than a model takes ({LONGEST} pixels on its longer side, \
             about 3.7 MB), and only a PNG or a JPEG can be scaled down here: convert it to one of those first.",
            image.media_type,
            bytes.len()
        ));
    }
    let decoded = image::load_from_memory(&bytes).map_err(|e| format!("The picture could not be read ({e})."))?;
    let mut longest = LONGEST.min(decoded.width().max(decoded.height()));
    loop {
        let scaled = if decoded.width().max(decoded.height()) > longest {
            decoded.resize(longest, longest, image::imageops::FilterType::Triangle)
        } else {
            decoded.clone()
        };
        let (data, media_type) = encoded(&scaled)?;
        if data.len() <= MOST_BYTES {
            return Ok(Image { media_type: media_type.into(), data: engine.encode(data) });
        }
        if longest <= 256 {
            return Err("The picture could not be made small enough to show.".into());
        }
        longest = longest * 3 / 4;
    }
}

/// A picture's bytes, as a PNG if it has transparency and that fits, else as a JPEG.
fn encoded(picture: &image::DynamicImage) -> Result<(Vec<u8>, &'static str), String> {
    if picture.color().has_alpha() {
        let mut png = Vec::new();
        picture
            .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
            .map_err(|e| format!("The picture could not be written ({e})."))?;
        if png.len() <= MOST_BYTES {
            return Ok((png, "image/png"));
        }
    }
    let mut jpeg = Vec::new();
    let rgb = image::DynamicImage::ImageRgb8(picture.to_rgb8());
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85);
    rgb.write_with_encoder(encoder).map_err(|e| format!("The picture could not be written ({e})."))?;
    Ok((jpeg, "image/jpeg"))
}

/// A picture's width and height, from its header: a PNG's, a JPEG's (through the `image` crate), a GIF's or a WebP's
/// (read here).
fn dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if let Ok(reader) = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()
        && let Ok(size) = reader.into_dimensions()
    {
        return Some(size);
    }
    let le16 = |at: usize| Some(u32::from(u16::from_le_bytes([*bytes.get(at)?, *bytes.get(at + 1)?])));
    if bytes.starts_with(b"GIF8") {
        return Some((le16(6)?, le16(8)?));
    }
    if bytes.len() >= 30 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        let le24 = |at: usize| Some(u32::from_le_bytes([*bytes.get(at)?, *bytes.get(at + 1)?, *bytes.get(at + 2)?, 0]));
        return match &bytes[12..16] {
            b"VP8X" => Some((le24(24)? + 1, le24(27)? + 1)),
            b"VP8L" => {
                let b = |at: usize| u32::from(bytes[at]);
                let w = 1 + (b(21) | ((b(22) & 0x3f) << 8));
                let h = 1 + ((b(22) >> 6) | (b(23) << 2) | ((b(24) & 0x0f) << 10));
                Some((w, h))
            }
            b"VP8 " => Some((le16(26)? & 0x3fff, le16(28)? & 0x3fff)),
            _ => None,
        };
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Image {
        let picture = image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, ((x * y) % 256) as u8])
        }));
        let mut bytes = Vec::new();
        picture.write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        Image { media_type: "image/png".into(), data: base64::engine::general_purpose::STANDARD.encode(bytes) }
    }

    #[test]
    fn a_picture_is_made_to_fit() {
        // Small: as it is.
        let small = png(40, 30);
        assert_eq!(fit(small.clone()).unwrap(), small);
        // Too wide: scaled down, its proportions kept.
        let wide = fit(png(3200, 800)).unwrap();
        let bytes = base64::engine::general_purpose::STANDARD.decode(&wide.data).unwrap();
        assert_eq!(dimensions(&bytes), Some((1568, 392)));
        assert!(bytes.len() <= MOST_BYTES);
        // A GIF too large is refused, saying why; one that fits goes as it is.
        let mut gif = b"GIF89a".to_vec();
        gif.extend_from_slice(&4000u16.to_le_bytes());
        gif.extend_from_slice(&10u16.to_le_bytes());
        let engine = &base64::engine::general_purpose::STANDARD;
        let large = Image { media_type: "image/gif".into(), data: engine.encode(&gif) };
        assert!(fit(large).unwrap_err().contains("4000×10"));
        gif[6..8].copy_from_slice(&100u16.to_le_bytes());
        let fine = Image { media_type: "image/gif".into(), data: engine.encode(&gif) };
        assert_eq!(fit(fine.clone()).unwrap(), fine);
        assert!(fit(Image { media_type: "image/png".into(), data: "%%%".into() }).is_err());
    }
}
