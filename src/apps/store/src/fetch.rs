//! What the store fetches to browse (repository files, pictures), kept on
//! disk with its ETag (decision 0028): browsing works offline, and a
//! refresh asks the server only whether the copy kept is still current.

use std::path::{Path, PathBuf};
use std::time::Duration;
use matte_http::{Client, Fetched};

/// A folder of copies, by URL.
#[derive(Debug, Clone)]
pub struct Cache {
    dir: PathBuf,
}

impl Cache {
    pub fn new(dir: &Path) -> Self {
        Cache {
            dir: dir.to_path_buf(),
        }
    }

    fn path(&self, url: &str) -> PathBuf {
        self.dir.join(&crate::install::sha256(url.as_bytes())[..32])
    }

    /// The copy kept of `url`, if there is one.
    pub fn kept(&self, url: &str) -> Option<Vec<u8>> {
        std::fs::read(self.path(url)).ok()
    }

    /// `url`, fresh: the copy kept when the server says it is current.
    pub fn fetch(&self, url: &str, limit: u64) -> Result<Vec<u8>, String> {
        let path = self.path(url);
        let tag_path = path.with_extension("etag");
        let tag = std::fs::read_to_string(&tag_path)
            .ok()
            .filter(|_| path.exists());
        let client = Client::new(Duration::from_secs(10), Duration::from_secs(30));
        match client.get_cached(url, &authorization(url), limit, tag.as_deref()) {
            Ok(Fetched::NotModified) => std::fs::read(&path).map_err(|e| e.to_string()),
            Ok(Fetched::Body { bytes, etag, .. }) => {
                let _ = std::fs::create_dir_all(&self.dir);
                let tmp = path.with_extension("new");
                if std::fs::write(&tmp, &bytes)
                    .and_then(|()| std::fs::rename(&tmp, &path))
                    .is_ok()
                {
                    match etag {
                        Some(e) => {
                            let _ = std::fs::write(&tag_path, e);
                        }
                        None => {
                            let _ = std::fs::remove_file(&tag_path);
                        }
                    }
                }
                Ok(bytes)
            }
            Err(matte_http::Error::Status(404)) => Err("there is no such file (404)".into()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Decode a picture (PNG, JPEG, WebP) and make it fill exactly `px`
/// (physical pixels), cut in the middle, for the UI thread to show with
/// `matte_picture::rgba_image` (premultiplied).
pub fn picture(
    bytes: &[u8],
    px: (u32, u32),
) -> Result<slint::SharedPixelBuffer<slint::Rgba8Pixel>, String> {
    let img = matte_picture::from_bytes(bytes)?.into_rgba8();
    Ok(matte_picture::rgba_buffer(&matte_picture::cover_rgba(
        &img, px,
    )))
}

/// The sign-in appd keeps for `url`'s host, as a header (issue #103): a
/// private repository's file. None without appd (headless runs, tests).
fn authorization(url: &str) -> matte_http::Headers {
    use matte_api::appd;
    match appd::call::<_, appd::AuthorizationReply>(
        appd::AUTHORIZATION,
        &appd::Url { url: url.into() },
    ) {
        Ok(appd::AuthorizationReply { header: Some(h) }) => vec![("Authorization".into(), h)],
        Ok(_) => Vec::new(),
        Err(e) => {
            log::debug!("store: no sign-in for {url}: {}", appd::reason(&e));
            Vec::new()
        }
    }
}
