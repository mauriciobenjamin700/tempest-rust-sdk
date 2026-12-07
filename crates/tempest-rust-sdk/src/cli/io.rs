//! What a command reads and writes: the working directory, the
//! environment, stdin and the two output streams.

use std::collections::BTreeMap;
use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

/// The world a `tempest` command runs in.
///
/// [`Tempest::run`](super::Tempest::run) builds it from the process; a test
/// builds it by hand, so a command never reads the machine's environment,
/// changes directory or writes to the terminal.
pub struct CliIo<'a> {
    /// The directory relative paths resolve against: the project root.
    pub cwd: PathBuf,
    /// The process environment.
    pub env: BTreeMap<String, String>,
    /// Where a prompt reads its answer.
    pub stdin: &'a mut dyn BufRead,
    /// Whether stdin is a terminal: Python's `sys.stdin.isatty()`.
    pub stdin_interactive: bool,
    /// Standard output.
    pub stdout: &'a mut dyn Write,
    /// Standard error.
    pub stderr: &'a mut dyn Write,
}

impl std::fmt::Debug for CliIo<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CliIo")
            .field("cwd", &self.cwd)
            .field("stdin_interactive", &self.stdin_interactive)
            .finish_non_exhaustive()
    }
}

impl CliIo<'_> {
    /// `typer.echo(text)`: `text` and a newline on stdout. A closed pipe is
    /// not an error worth reporting.
    pub fn echo(&mut self, text: &str) {
        let _ = writeln!(self.stdout, "{text}");
    }

    /// `typer.echo(text, err=True)`: `text` and a newline on stderr.
    pub fn echo_err(&mut self, text: &str) {
        let _ = writeln!(self.stderr, "{text}");
    }

    /// A non-empty environment variable: Python's `os.environ.get(name)`
    /// read for truthiness.
    #[must_use]
    pub fn var(&self, name: &str) -> Option<&str> {
        self.env
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }

    /// `path` against the working directory, `~` expanded from `HOME`.
    #[must_use]
    pub fn resolve(&self, path: &str) -> PathBuf {
        let expanded: PathBuf = match path.strip_prefix("~/") {
            Some(rest) => self
                .env
                .get("HOME")
                .map_or_else(|| PathBuf::from(path), |home| Path::new(home).join(rest)),
            None => PathBuf::from(path),
        };
        if expanded.is_absolute() {
            expanded
        } else {
            self.cwd.join(expanded)
        }
    }

    /// Print `prompt` on stderr and read one line, without the line ending.
    /// `None` at end of input.
    pub fn prompt(&mut self, prompt: &str) -> Option<String> {
        let _ = write!(self.stderr, "{prompt}");
        let _ = self.stderr.flush();
        let mut line: String = String::new();
        let read: usize = self.stdin.read_line(&mut line).ok()?;
        let _ = writeln!(self.stderr);
        if read == 0 {
            return None;
        }
        Some(line.trim_end_matches(['\n', '\r']).to_owned())
    }

    /// Prompt for a secret without terminal echo: Python's `getpass.getpass`.
    ///
    /// When [`stdin_interactive`](Self::stdin_interactive) is `true` and the
    /// process stdin is a terminal, reads from the controlling terminal with
    /// echo disabled via `rpassword` and prints no warning. Otherwise — or
    /// when opening the terminal fails — prints Python's fallback warning on
    /// stderr and falls back to [`prompt`](Self::prompt).
    pub fn prompt_password(&mut self, prompt: &str) -> Option<String> {
        self.prompt_password_with(prompt, |text| {
            if std::io::stdin().is_terminal() {
                rpassword::prompt_password(text)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotConnected,
                    "stdin is not a terminal",
                ))
            }
        })
    }

    fn prompt_password_with(
        &mut self,
        prompt: &str,
        read_tty: impl FnOnce(&str) -> std::io::Result<String>,
    ) -> Option<String> {
        if self.stdin_interactive
            && let Ok(secret) = read_tty(prompt)
        {
            return Some(secret);
        }
        self.echo_err("Warning: Password input may be echoed.");
        self.prompt(prompt)
    }
}

/// Run `body` with a [`CliIo`] over the real process: its working
/// directory, environment, stdin and terminal.
pub(super) fn with_process_io<T>(body: impl FnOnce(&mut CliIo<'_>) -> T) -> T {
    let stdin = std::io::stdin();
    let interactive: bool = stdin.is_terminal();
    let mut input = stdin.lock();
    let mut output = std::io::stdout().lock();
    let mut errors = std::io::stderr().lock();
    let mut io: CliIo<'_> = CliIo {
        cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
        env: std::env::vars_os()
            .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
            .collect(),
        stdin: &mut input,
        stdin_interactive: interactive,
        stdout: &mut output,
        stderr: &mut errors,
    };
    body(&mut io)
}

/// One assignment out of a `.env` file: `KEY=value`, optionally
/// `export`-prefixed and quoted.
///
/// Ported from `tempest_fastapi_sdk`'s `read_dotenv_key`: interpolation and
/// multi-line values are not read; `None` when the file is absent or holds
/// no non-empty assignment for `key`.
#[must_use]
pub fn read_dotenv_key(env_file: &Path, key: &str) -> Option<String> {
    let text: String = std::fs::read_to_string(env_file).ok()?;
    for raw in text.lines() {
        let line: &str = raw.trim();
        if line.is_empty() || line.starts_with('#') || !line.contains('=') {
            continue;
        }
        let (name, value) = line
            .strip_prefix("export ")
            .unwrap_or(line)
            .split_once('=')?;
        if name.trim() != key {
            continue;
        }
        let mut candidate: &str = value.trim();
        let bytes: &[u8] = candidate.as_bytes();
        if bytes.len() >= 2
            && bytes[0] == bytes[bytes.len() - 1]
            && matches!(bytes[0], b'"' | b'\'')
        {
            candidate = &candidate[1..candidate.len() - 1];
        }
        if !candidate.is_empty() {
            return Some(candidate.to_owned());
        }
    }
    None
}

/// `url` with a relative SQLite path resolved against `cwd`: a command
/// reads the project's `sqlite+aiosqlite:///./app.db` from the project
/// root, as Python does from its working directory, without changing the
/// process's own.
#[cfg(feature = "db")]
pub(super) fn anchor_sqlite(url: &str, cwd: &Path) -> String {
    let Some((scheme, path)) = url.split_once(":///") else {
        return url.to_owned();
    };
    if !scheme.starts_with("sqlite")
        || path.is_empty()
        || path.starts_with('/')
        || path.starts_with(":memory:")
    {
        return url.to_owned();
    }
    format!("{scheme}:///{}", cwd.join(path).display())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::io::Cursor;
    use std::path::PathBuf;

    use super::{CliIo, read_dotenv_key};

    #[test]
    fn read_dotenv_key_reads_exported_and_quoted_values() {
        let path: std::path::PathBuf =
            std::env::temp_dir().join(format!("trs-cli-dotenv-{}", std::process::id()));
        std::fs::write(&path, "# x\nexport SERVER_PORT=\"9100\"\nOTHER='a'\n").expect("writes");
        assert_eq!(
            read_dotenv_key(&path, "SERVER_PORT").as_deref(),
            Some("9100")
        );
        assert_eq!(read_dotenv_key(&path, "OTHER").as_deref(), Some("a"));
        assert_eq!(read_dotenv_key(&path, "MISSING"), None);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn prompt_password_hides_without_warning_on_interactive_terminal() {
        let mut input = Cursor::new(b"fallback\n".as_slice());
        let (mut stdout, mut stderr): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
        let mut io: CliIo<'_> = CliIo {
            cwd: PathBuf::from("."),
            env: BTreeMap::new(),
            stdin: &mut input,
            stdin_interactive: true,
            stdout: &mut stdout,
            stderr: &mut stderr,
        };
        let secret: Option<String> =
            io.prompt_password_with("Password: ", |prompt| Ok(format!("tty:{prompt}")));
        assert_eq!(secret.as_deref(), Some("tty:Password: "));
        assert!(stderr.is_empty());
    }

    #[test]
    fn prompt_password_falls_back_with_warning_when_non_interactive_or_no_tty() {
        for interactive in [false, true] {
            let mut input = Cursor::new(b"Sup3rSecret!\n".as_slice());
            let (mut stdout, mut stderr): (Vec<u8>, Vec<u8>) = (Vec::new(), Vec::new());
            let mut io: CliIo<'_> = CliIo {
                cwd: PathBuf::from("."),
                env: BTreeMap::new(),
                stdin: &mut input,
                stdin_interactive: interactive,
                stdout: &mut stdout,
                stderr: &mut stderr,
            };
            let secret: Option<String> = io.prompt_password_with("Password: ", |_| {
                assert!(interactive, "non-interactive prompt must not open the tty");
                Err(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "no controlling tty",
                ))
            });
            assert_eq!(secret.as_deref(), Some("Sup3rSecret!"));
            assert_eq!(
                String::from_utf8(stderr).expect("utf-8"),
                "Warning: Password input may be echoed.\nPassword: \n"
            );
        }
    }
}
