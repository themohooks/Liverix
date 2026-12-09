//! Start with the operating system (current user only, no administrator
//! rights): Windows — value `Liverix` under
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`; Linux —
//! `~/.config/autostart/liverix.desktop`; macOS — a LaunchAgent
//! `~/Library/LaunchAgents/ru.liverix.gui.plist`.
//!
//! The entry runs this executable with `args` (the project or the server,
//! then `gui`, optionally `--minimized`).

use std::path::{Path, PathBuf};

#[cfg(any(windows, test))]
const NAME: &str = "Liverix";
const LABEL: &str = "ru.liverix.gui";

/// Whether an entry exists.
pub fn is_enabled() -> bool {
    imp::read().is_some()
}

/// Create or replace the entry.
pub fn enable(args: &[String]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    imp::write(&exe, args)
}

pub fn disable() -> Result<(), String> {
    imp::remove()
}

/// Rewrite an existing entry with the current executable (after an update
/// or a move the old path would no longer start).
pub fn refresh(args: &[String]) {
    let Ok(exe) = std::env::current_exe() else { return };
    #[cfg(windows)]
    let want = command_line(&exe, args);
    #[cfg(target_os = "linux")]
    let want = desktop_entry(&exe, args);
    #[cfg(target_os = "macos")]
    let want = launch_agent(&exe, args);
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    let want = String::new();
    if let Some(cur) = imp::read()
        && cur != want
    {
        let _ = imp::write(&exe, args);
    }
}

/// Windows command line: every part quoted (paths may contain spaces).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn command_line(exe: &Path, args: &[String]) -> String {
    std::iter::once(exe.display().to_string()).chain(args.iter().cloned()).map(|a| quote_win(&a)).collect::<Vec<_>>().join(" ")
}

fn quote_win(a: &str) -> String {
    // backslashes before a quote and at the end are doubled (CommandLineToArgvW)
    let mut out = String::from('"');
    let mut slashes = 0;
    for ch in a.chars() {
        match ch {
            '\\' => slashes += 1,
            '"' => {
                out.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                out.push('"');
                slashes = 0;
                continue;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', slashes));
                slashes = 0;
                out.push(ch);
                continue;
            }
        }
    }
    out.extend(std::iter::repeat_n('\\', slashes * 2));
    out.push('"');
    out
}

/// Freedesktop autostart entry.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub fn desktop_entry(exe: &Path, args: &[String]) -> String {
    let exec = std::iter::once(exe.display().to_string()).chain(args.iter().cloned()).map(|a| quote_exec(&a)).collect::<Vec<_>>().join(" ");
    format!(
        "[Desktop Entry]\nType=Application\nName=Liverix\nComment=Управление эфиром телеканала\nExec={exec}\nIcon=liverix\nTerminal=false\nX-GNOME-Autostart-enabled=true\n"
    )
}

/// Desktop Entry `Exec` quoting: inside `"…"` the characters `"`, `` ` ``,
/// `$` and `\` take a backslash, and the string value is unescaped once
/// more before that (so `\$` is written `\\$`, `\` is `\\\\`); `%` is
/// doubled (field codes).
fn quote_exec(a: &str) -> String {
    let mut out = String::from('"');
    for ch in a.chars() {
        match ch {
            '"' | '`' | '$' => {
                out.push_str(r"\\");
                out.push(ch);
            }
            '\\' => out.push_str(r"\\\\"),
            '%' => out.push_str("%%"),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// macOS LaunchAgent started at login.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
pub fn launch_agent(exe: &Path, args: &[String]) -> String {
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let items = std::iter::once(exe.display().to_string())
        .chain(args.iter().cloned())
        .map(|a| format!("        <string>{}</string>\n", esc(&a)))
        .collect::<String>();
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n    <key>Label</key>\n    <string>{LABEL}</string>\n    <key>ProgramArguments</key>\n    <array>\n{items}    </array>\n    <key>RunAtLoad</key>\n    <true/>\n</dict>\n</plist>\n"
    )
}

#[allow(dead_code)]
fn file_in(dir: Option<PathBuf>, rel: &str) -> Option<PathBuf> {
    Some(dir?.join(rel))
}

#[cfg(windows)]
mod imp {
    use std::path::Path;

    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
    };

    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub fn read() -> Option<String> {
        let (key, name) = (wide(KEY), wide(super::NAME));
        let mut buf = vec![0u16; 4096];
        let mut len = (buf.len() * 2) as u32;
        // SAFETY: valid NUL-terminated strings, buffer of `len` bytes.
        let r = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if r != ERROR_SUCCESS {
            return None;
        }
        let n = (len as usize / 2).saturating_sub(1);
        Some(String::from_utf16_lossy(&buf[..n]))
    }

    pub fn write(exe: &Path, args: &[String]) -> Result<(), String> {
        let value = wide(&super::command_line(exe, args));
        let (key, name) = (wide(KEY), wide(super::NAME));
        // SAFETY: valid NUL-terminated strings; size in bytes includes the NUL.
        let r = unsafe {
            RegSetKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr(), REG_SZ, value.as_ptr().cast(), (value.len() * 2) as u32)
        };
        if r == ERROR_SUCCESS { Ok(()) } else { Err(format!("реестр: ошибка {r}")) }
    }

    pub fn remove() -> Result<(), String> {
        let (key, name) = (wide(KEY), wide(super::NAME));
        // SAFETY: valid NUL-terminated strings.
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, key.as_ptr(), name.as_ptr()) };
        // ERROR_FILE_NOT_FOUND: nothing to remove
        if r == ERROR_SUCCESS || r == 2 { Ok(()) } else { Err(format!("реестр: ошибка {r}")) }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
mod imp {
    use std::path::{Path, PathBuf};

    fn path() -> Option<PathBuf> {
        #[cfg(target_os = "linux")]
        return super::file_in(dirs::config_dir(), "autostart/liverix.desktop");
        #[cfg(target_os = "macos")]
        return super::file_in(dirs::home_dir(), &format!("Library/LaunchAgents/{}.plist", super::LABEL));
    }

    pub fn read() -> Option<String> {
        std::fs::read_to_string(path()?).ok()
    }

    pub fn write(exe: &Path, args: &[String]) -> Result<(), String> {
        let p = path().ok_or("не найдена папка настроек")?;
        #[cfg(target_os = "linux")]
        let text = super::desktop_entry(exe, args);
        #[cfg(target_os = "macos")]
        let text = super::launch_agent(exe, args);
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        std::fs::write(&p, text).map_err(|e| e.to_string())
    }

    pub fn remove() -> Result<(), String> {
        match path().map(std::fs::remove_file) {
            Some(Err(e)) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod imp {
    use std::path::Path;
    pub fn read() -> Option<String> {
        None
    }
    pub fn write(_: &Path, _: &[String]) -> Result<(), String> {
        Err("автозапуск не поддерживается в этой системе".into())
    }
    pub fn remove() -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> Vec<String> {
        vec!["-p".into(), r"C:\Мои проекты\tv".into(), "gui".into(), "--minimized".into()]
    }

    #[test]
    fn windows_command_line_quotes_every_part() {
        let s = command_line(Path::new(r"C:\Program Files\Liverix\liverix.exe"), &args());
        assert_eq!(s, r#""C:\Program Files\Liverix\liverix.exe" "-p" "C:\Мои проекты\tv" "gui" "--minimized""#);
        assert_eq!(quote_win(r"C:\dir\"), r#""C:\dir\\""#, "a trailing backslash must not escape the quote");
        assert_eq!(quote_win(r#"a"b"#), r#""a\"b""#);
    }

    #[test]
    fn desktop_entry_escapes_exec() {
        let e = desktop_entry(Path::new("/opt/liverix/liverix"), &["-p".into(), "/home/u/my $tv 100%".into(), "gui".into()]);
        assert!(e.starts_with("[Desktop Entry]\n"));
        assert!(e.contains(r#"Exec="/opt/liverix/liverix" "-p" "/home/u/my \\$tv 100%%" "gui""#), "{e}");
        assert!(e.contains("Terminal=false"));
    }

    #[test]
    fn launch_agent_lists_arguments() {
        let p = launch_agent(Path::new("/Applications/Liverix.app/Contents/MacOS/liverix"), &["gui".into(), "--minimized".into()]);
        assert!(p.contains("<string>ru.liverix.gui</string>"));
        assert!(p.contains("<string>/Applications/Liverix.app/Contents/MacOS/liverix</string>\n        <string>gui</string>"));
        assert!(p.contains("<key>RunAtLoad</key>\n    <true/>"));
        let _ = NAME;
    }
}
