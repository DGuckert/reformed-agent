pub(super) fn normalized_image_content_type(content_type: Option<&str>) -> Option<String> {
    let mime = content_type?.split(';').next()?.trim().to_ascii_lowercase();
    mime.starts_with("image/").then_some(mime)
}

pub(super) fn image_extension_from_content_type(
    content_type: Option<&str>,
) -> Option<&'static str> {
    let normalized = normalized_image_content_type(content_type)?;
    match normalized.as_str() {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/bmp" => Some("bmp"),
        "image/tiff" => Some("tiff"),
        "image/svg+xml" => Some("svg"),
        "image/heic" => Some("heic"),
        "image/heif" => Some("heif"),
        "image/avif" => Some("avif"),
        _ => None,
    }
}

pub(super) fn remote_image_file_name(image_url: &str, content_type: Option<&str>) -> String {
    let path = image_url.split(['#', '?']).next().unwrap_or_default();
    let base = path
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .trim();
    let name = if base.is_empty() { "image" } else { base };
    if std::path::Path::new(name).extension().is_some() {
        return name.to_owned();
    }
    let ext = image_extension_from_content_type(content_type).unwrap_or("png");
    format!("{name}.{ext}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_url_extension_takes_precedence_over_the_header() {
        assert_eq!(
            remote_image_file_name(
                "https://example.org/diagram.svg?size=x#part",
                Some("image/png")
            ),
            "diagram.svg"
        );
        assert_eq!(
            remote_image_file_name("///#cover?ext=.svg", Some(" IMAGE/JPEG ; quality=90")),
            "image.jpg"
        );
    }
}
