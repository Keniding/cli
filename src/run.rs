//! Build an application quietly and run its console commands.

use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::package_manager::PackageManager;
use crate::project::Project;
use crate::style::Colors;

/// A build that failed, with the compiler's errors as it rendered them.
#[derive(Debug)]
pub struct Failed {
    pub diagnostics: String,
    pub code: u8,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("the application doesn't compile")
    }
}

impl std::error::Error for Failed {}

/// A tool's program name, which on Windows is the `.cmd` or `.bat` shim the tool installs.
pub fn program(tool: &str) -> String {
    match tool {
        "npm" | "npx" if cfg!(windows) => format!("{tool}.cmd"),
        "composer" | "herd" | "valet" if cfg!(windows) => format!("{tool}.bat"),
        // npm installs these as `.cmd` shims, but Bun and standalone installers as executables...
        "pnpm" | "yarn" if cfg!(windows) => windows_program(tool),
        tool => tool.to_owned(),
    }
}

/// The first `tool.exe` or `tool.cmd` on `PATH`, as the shell would find it, or `tool` itself.
fn windows_program(tool: &str) -> String {
    std::env::split_paths(&crate::toolchain::path())
        .find_map(|directory| {
            ["exe", "cmd"]
                .into_iter()
                .find(|extension| directory.join(format!("{tool}.{extension}")).is_file())
                .map(|extension| match extension {
                    "exe" => tool.to_owned(),
                    extension => format!("{tool}.{extension}"),
                })
        })
        .unwrap_or_else(|| tool.to_owned())
}

/// A command running `tool`, which also finds Rust and Go where their installers put them.
pub fn tool(name: &str) -> Command {
    let mut command = Command::new(program(name));
    command.env("PATH", crate::toolchain::path());
    command
}

/// Run `command`, showing its output only when it fails.
pub fn succeed(command: &mut Command, failure: &str) -> Result<()> {
    let output = command
        .stdin(Stdio::null())
        .output()
        .with_context(|| failure.to_owned())?;
    if !output.status.success() {
        let mut detail = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        if detail.is_empty() {
            detail = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        }
        bail!("{failure}\n{detail}");
    }
    Ok(())
}

/// Run an application command: Artisan for PHP, or the application's binary for Rust and Go, built
/// first without Cargo's or Go's output.
pub fn command(project: &Project, args: Vec<OsString>) -> Result<ExitCode> {
    let built = match project {
        Project::Rust(root) => build_rust(root, true),
        Project::Go(root) => build_go(root, true),
        Project::Php(root) => {
            let mut command = Command::new(program("php"));
            command.arg("artisan").args(args).current_dir(root);
            return replace(command);
        }
    };
    let executable = match built {
        Ok(executable) => executable,
        Err(error) => {
            return match error.downcast::<Failed>() {
                Ok(failed) => {
                    eprint!("{}", failed.diagnostics);
                    Ok(ExitCode::from(failed.code))
                }
                Err(error) => Err(error),
            };
        }
    };
    let mut command = Command::new(executable);
    command.args(args).current_dir(project.root());
    replace(command)
}

/// Run the project's `dev` script with the package manager its lock file names (npm without one),
/// or `composer run dev` for PHP, which starts the server too.
pub fn dev(project: &Project) -> Result<ExitCode> {
    let mut command = match project {
        Project::Php(_) => {
            let mut composer = tool("composer");
            composer.args(["run", "dev"]);
            composer
        }
        Project::Rust(root) | Project::Go(root) => PackageManager::detect(root).run_script("dev"),
    };
    command.current_dir(project.root());
    replace(command)
}

/// Build the application's binary, showing compiler errors only when the build fails.
pub fn build_rust(root: &Path, progress: bool) -> Result<PathBuf> {
    let format = match Colors::stderr() {
        Colors::Plain => "json",
        _ => "json-diagnostic-rendered-ansi",
    };
    let mut command = tool("cargo");
    command
        .args(["build", "--quiet", "--message-format", format])
        .current_dir(root);
    let output = quietly(command, progress).context("couldn't run Cargo")?;

    // Canonicalize both paths because Cargo may omit the Windows verbatim prefix...
    let manifest = root.join("Cargo.toml").canonicalize()?;
    let mut executables = Vec::new();
    let mut diagnostics = String::new();
    for message in output.stdout.split(|byte| *byte == b'\n') {
        let Ok(message) = serde_json::from_slice::<serde_json::Value>(message) else {
            continue;
        };
        match message["reason"].as_str() {
            Some("compiler-artifact")
                if message["target"]["kind"]
                    .as_array()
                    .is_some_and(|kinds| kinds.iter().any(|kind| kind == "bin"))
                    && message["manifest_path"]
                        .as_str()
                        .and_then(|path| Path::new(path).canonicalize().ok())
                        .as_ref()
                        == Some(&manifest) =>
            {
                executables.extend(message["executable"].as_str().map(PathBuf::from));
            }
            Some("compiler-message") if message["message"]["level"] != "warning" => {
                diagnostics.push_str(message["message"]["rendered"].as_str().unwrap_or_default());
            }
            _ => {}
        }
    }
    if !output.status.success() {
        diagnostics.push_str(&without_warnings(&String::from_utf8_lossy(&output.stderr)));
        bail!(Failed {
            diagnostics,
            code: exit_code(&output),
        });
    }
    match <[PathBuf; 1]>::try_from(executables) {
        Ok([executable]) => Ok(executable),
        Err(executables) if executables.is_empty() => bail!("the application has no binary"),
        Err(_) => bail!("the application has several binaries; keep one in `src/main.rs`"),
    }
}

/// Cargo's own messages without its warnings, such as unused dependencies. Each message starts
/// with an unindented line, and its details follow indented.
fn without_warnings(stderr: &str) -> String {
    let mut warning = false;
    stderr
        .split_inclusive('\n')
        .filter(|line| {
            if !line.starts_with([' ', '\n']) {
                warning = console::strip_ansi_codes(line).starts_with("warning");
            }
            !warning
        })
        .collect()
}

/// Build the application into `app`, which the starter app's `.gitignore` excludes.
pub fn build_go(root: &Path, progress: bool) -> Result<PathBuf> {
    let executable = root.join(if cfg!(windows) { "app.exe" } else { "app" });
    let mut command = tool("go");
    command
        .arg("build")
        .arg("-o")
        .arg(&executable)
        .arg(".")
        .current_dir(root);
    let output = quietly(command, progress).context("couldn't run Go")?;
    if !output.status.success() {
        bail!(Failed {
            diagnostics: String::from_utf8_lossy(&output.stderr).into_owned(),
            code: exit_code(&output),
        });
    }
    Ok(executable)
}

/// Run a build with its output captured. A build still running after a second shows a spinner,
/// which disappears when the build ends, so commands that need no compiling print nothing extra.
fn quietly(mut command: Command, progress: bool) -> std::io::Result<Output> {
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || sender.send(child.wait_with_output()));
    match receiver.recv_timeout(Duration::from_secs(1)) {
        Ok(output) => output,
        Err(_) => {
            let spinner =
                (progress && std::io::stderr().is_terminal()).then(|| crate::style::transient_spinner("Compiling..."));
            let output = receiver.recv().map_err(std::io::Error::other);
            drop(spinner);
            output?
        }
    }
}

fn exit_code(output: &Output) -> u8 {
    output
        .status
        .code()
        .and_then(|code| u8::try_from(code).ok())
        .unwrap_or(1)
}

/// Replace this process with `command` on Unix, preserving terminal and signal handling. Windows
/// waits for it instead.
pub fn replace(mut command: Command) -> Result<ExitCode> {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        Err(command.exec()).context("couldn't start the application command")
    }
    #[cfg(not(unix))]
    {
        let status = command.status().context("couldn't start the application command")?;
        Ok(ExitCode::from(
            status.code().and_then(|code| u8::try_from(code).ok()).unwrap_or(1),
        ))
    }
}
