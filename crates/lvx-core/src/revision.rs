//! Revision tags of documents (`ETag` / `If-Match`) on their way through
//! a proxy.

/// The tag as the server made it. A proxy that compresses an answer marks
/// its tag: Caddy and Apache append the encoding (`"1a2b-gzip"`), nginx
/// makes it weak (`W/"1a2b"`). None of them undoes that in `If-Match`, so
/// a save would look like a conflict with another operator.
pub fn plain(tag: &str) -> String {
    let tag = tag.trim();
    let tag = tag.strip_prefix("W/").unwrap_or(tag);
    let Some(inner) = tag.strip_prefix('"').and_then(|t| t.strip_suffix('"')) else { return tag.to_string() };
    let inner = ["-gzip", "-zstd", "-br", "-deflate"].iter().find_map(|e| inner.strip_suffix(e)).unwrap_or(inner);
    format!("\"{inner}\"")
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn marks_of_a_proxy_are_taken_off() {
        for t in ["\"1a2b\"", "\"1a2b-gzip\"", "\"1a2b-zstd\"", "\"1a2b-br\"", "W/\"1a2b\"", " W/\"1a2b-gzip\" "] {
            assert_eq!(plain(t), "\"1a2b\"", "{t}");
        }
        assert_eq!(plain("*"), "*");
        assert_eq!(plain("\"1a2b-other\""), "\"1a2b-other\"");
    }
}
