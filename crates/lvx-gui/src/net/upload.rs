//! Sending local files to a remote server in parts: a dropped connection
//! resumes where the server's copy ends.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::api::Api;

/// One request carries this much (the server accepts up to 64 MiB).
const PART: usize = 4 * 1024 * 1024;
/// Failed parts in a row before giving up.
const RETRIES: u32 = 6;
/// Error of a transfer stopped by the user.
pub const CANCELLED: &str = "Отменено";

/// What an uploaded file becomes on the server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Imported into the channel's media library (a job).
    Media,
    /// Font of the graphics.
    Font,
    /// Picture or animation of the graphics / settings.
    Asset,
    /// Channel archive to import.
    Archive,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Media => "media",
            Kind::Font => "font",
            Kind::Asset => "asset",
            Kind::Archive => "archive",
        }
    }
}

impl Api {
    /// Upload `file` for `channel` (archives: no channel). `finish` goes
    /// with the last request (media: kind, category, folder); returns the
    /// server's answer to it (`{"path"}` or `{"job"}`). `progress` gets
    /// (sent, total) bytes and stops the upload by returning false.
    pub fn upload(
        &self,
        channel: Option<&str>,
        kind: Kind,
        file: &Path,
        finish: &Value,
        progress: &dyn Fn(u64, u64) -> bool,
    ) -> Result<Value, String> {
        let size = std::fs::metadata(file).map_err(|e| format!("{}: {e}", file.display()))?.len();
        let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
        let create = match channel {
            Some(ch) => format!("/channels/{ch}/uploads"),
            None => "/uploads".into(),
        };
        let up = self.post(&create, &json!({ "kind": kind.name(), "name": name, "size": size }))?;
        let id = up["id"].as_str().ok_or("сервер не принял загрузку")?.to_string();
        let r = self.send_parts(&id, file, size, progress);
        if let Err(e) = r {
            let _ = self.delete(&format!("/uploads/{id}"));
            return Err(e);
        }
        self.patient(300).post(&format!("/uploads/{id}/finish"), finish)
    }

    fn send_parts(&self, id: &str, file: &Path, size: u64, progress: &dyn Fn(u64, u64) -> bool) -> Result<(), String> {
        let mut f = std::fs::File::open(file).map_err(|e| format!("{}: {e}", file.display()))?;
        let slow = self.patient(600);
        let mut buf = vec![0u8; PART];
        let (mut offset, mut failures) = (0u64, 0u32);
        if !progress(0, size) {
            return Err(CANCELLED.into());
        }
        while offset < size {
            f.seek(SeekFrom::Start(offset)).map_err(|e| e.to_string())?;
            let n = read_full(&mut f, &mut buf).map_err(|e| format!("{}: {e}", file.display()))?;
            if n == 0 {
                return Err(format!("{}: файл стал короче во время загрузки", file.display()));
            }
            match slow.put_bytes(&format!("/uploads/{id}?offset={offset}"), "application/octet-stream", &buf[..n]) {
                Ok(v) => {
                    offset = v["offset"].as_u64().unwrap_or(offset + n as u64);
                    failures = 0;
                    if !progress(offset, size) {
                        return Err(CANCELLED.into());
                    }
                }
                Err(e) => {
                    failures += 1;
                    if failures >= RETRIES || e.starts_with("Нет доступа") {
                        return Err(e);
                    }
                    std::thread::sleep(Duration::from_secs(2 * failures as u64));
                    // continue from what actually arrived
                    if let Ok(v) = self.get::<Value>(&format!("/uploads/{id}")) {
                        offset = v["offset"].as_u64().unwrap_or(offset);
                    }
                }
            }
        }
        Ok(())
    }
}

fn read_full(f: &mut std::fs::File, buf: &mut [u8]) -> std::io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}
