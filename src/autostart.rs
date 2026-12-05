//! Start at login: the standard XDG autostart entry, pointing at the binary that is running,
//! started hidden in the tray.

use std::path::{Path, PathBuf};
use std::{env, fs, io};

use crate::APP_ID;

fn path() -> PathBuf {
    crate::settings::base_dir("XDG_CONFIG_HOME", ".config").join(format!("autostart/{APP_ID}.desktop"))
}

pub fn enabled() -> bool {
    path().exists()
}

pub fn set(on: bool) -> io::Result<()> {
    set_at(&path(), on, &env::current_exe()?)
}

fn set_at(path: &Path, on: bool, program: &Path) -> io::Result<()> {
    if !on {
        return match fs::remove_file(path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    fs::write(path, entry(program))
}

/// The desktop entry. The path is quoted as the Desktop Entry Specification asks, so that one
/// with spaces or quotes in it still starts.
fn entry(program: &Path) -> String {
    let mut quoted = String::new();
    for character in program.to_string_lossy().chars() {
        if matches!(character, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    let quoted = quoted.replace('\\', "\\\\").replace('%', "%%");
    format!(
        "[Desktop Entry]\nType=Application\nName=Hermes\nExec=\"{quoted}\" --hidden\nIcon={APP_ID}\nTerminal=false\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_and_removes_the_entry() {
        let dir = env::temp_dir().join(format!("hermes-test-{}-autostart", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("autostart/x.desktop");
        set_at(&path, false, Path::new("/bin/hermes")).unwrap(); // nothing to remove is fine
        set_at(&path, true, Path::new("/opt/my apps/hermes")).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert!(
            written.contains("\nExec=\"/opt/my apps/hermes\" --hidden\n"),
            "{written}"
        );
        assert!(written.starts_with("[Desktop Entry]\nType=Application\n"));
        set_at(&path, false, Path::new("/bin/hermes")).unwrap();
        assert!(!path.exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn quotes_what_a_desktop_entry_reads_specially() {
        let line = |program: &str| entry(Path::new(program)).lines().nth(3).unwrap().to_string();
        assert_eq!(line("/a/b"), r#"Exec="/a/b" --hidden"#);
        assert_eq!(line(r#"/a"b"#), r#"Exec="/a\\"b" --hidden"#);
        assert_eq!(line("/a$b"), r#"Exec="/a\\$b" --hidden"#);
        assert_eq!(line(r"/a\b"), r#"Exec="/a\\\\b" --hidden"#);
        assert_eq!(line("/100%"), r#"Exec="/100%%" --hidden"#);
    }
}
