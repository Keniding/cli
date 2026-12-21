//! Node package managers, ported from laravel/installer's `NodePackageManager` enum and its
//! `--npm`, `--pnpm`, `--bun`, and `--yarn` options, for every language's frontend dependencies.

use std::fs;
use std::path::Path;
use std::process::Command;

use anyhow::Result;
use clap::Args;

use crate::run;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PackageManager {
    #[default]
    Npm,
    Yarn,
    Pnpm,
    Bun,
}

/// The package manager options, which every language accepts.
#[derive(Args, Clone, Copy, Default)]
#[command(next_help_heading = "Node options")]
pub struct PackageManagerOptions {
    /// Install and build NPM dependencies
    #[arg(long)]
    pub npm: bool,
    /// Install and build NPM dependencies via PNPM
    #[arg(long)]
    pub pnpm: bool,
    /// Install and build NPM dependencies via Bun
    #[arg(long)]
    pub bun: bool,
    /// Install and build NPM dependencies via Yarn
    #[arg(long)]
    pub yarn: bool,
}

impl PackageManagerOptions {
    /// The package manager the developer passed, with laravel/installer's precedence when they
    /// passed several: pnpm, then Bun, then Yarn, then npm.
    pub fn chosen(self) -> Option<PackageManager> {
        [
            (self.pnpm, PackageManager::Pnpm),
            (self.bun, PackageManager::Bun),
            (self.yarn, PackageManager::Yarn),
            (self.npm, PackageManager::Npm),
        ]
        .into_iter()
        .find_map(|(given, manager)| given.then_some(manager))
    }
}

impl PackageManager {
    /// Every package manager, in laravel/installer's order.
    pub const ALL: [Self; 4] = [Self::Npm, Self::Yarn, Self::Pnpm, Self::Bun];

    /// Every package manager's lock files.
    pub const ALL_LOCK_FILES: [&str; 5] = [
        "package-lock.json",
        "yarn.lock",
        "pnpm-lock.yaml",
        "bun.lock",
        "bun.lockb",
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Yarn => "yarn",
            Self::Pnpm => "pnpm",
            Self::Bun => "bun",
        }
    }

    /// The command that installs dependencies without running their scripts.
    pub fn install_command(self) -> String {
        format!("{} install --ignore-scripts", self.name())
    }

    /// The command that runs a `package.json` script, followed by the script's name.
    pub const fn run_command(self) -> &'static str {
        match self {
            Self::Npm => "npm run",
            Self::Yarn => "yarn",
            Self::Pnpm => "pnpm",
            Self::Bun => "bun run",
        }
    }

    pub fn build_command(self) -> String {
        format!("{} build", self.run_command())
    }

    /// The command that runs a package's binary, downloading the package when it's missing.
    pub const fn run_local_or_remote_command(self) -> &'static str {
        match self {
            Self::Npm | Self::Yarn => "npx",
            Self::Pnpm => "pnpm dlx",
            Self::Bun => "bunx",
        }
    }

    pub const fn lock_files(self) -> &'static [&'static str] {
        match self {
            Self::Npm => &["package-lock.json"],
            Self::Yarn => &["yarn.lock"],
            Self::Pnpm => &["pnpm-lock.yaml"],
            Self::Bun => &["bun.lock", "bun.lockb"],
        }
    }

    /// Where to install the package manager, for the error when it's missing.
    pub const fn install_hint(self) -> &'static str {
        match self {
            Self::Npm => "install Node.js from https://nodejs.org",
            Self::Yarn => "install Yarn from https://yarnpkg.com/getting-started/install",
            Self::Pnpm => "install pnpm from https://pnpm.io/installation",
            Self::Bun => "install Bun from https://bun.sh",
        }
    }

    /// The package manager whose lock file `directory` has, as laravel/installer decides when no
    /// option names one: Yarn, pnpm, then Bun, and npm otherwise.
    pub fn detect(directory: &Path) -> Self {
        Self::ALL
            .into_iter()
            .filter(|manager| *manager != Self::Npm)
            .find(|manager| manager.lock_files().iter().any(|lock| directory.join(lock).is_file()))
            .unwrap_or(Self::Npm)
    }

    /// Whether the package manager runs.
    pub fn is_installed(self) -> bool {
        self.program().arg("--version").output().is_ok()
    }

    /// A command running the package manager.
    pub fn program(self) -> Command {
        run::tool(self.name())
    }

    /// A command running the `package.json` script `script`.
    pub fn run_script(self, script: &str) -> Command {
        let mut words = self.run_command().split_whitespace();
        let mut command = run::tool(words.next().unwrap_or(self.name()));
        command.args(words).arg(script);
        command
    }

    /// Delete the other package managers' lock files in `directory`, so they don't pin versions
    /// this package manager doesn't read.
    pub fn remove_other_lock_files(self, directory: &Path) {
        for lock in Self::ALL_LOCK_FILES {
            if !self.lock_files().contains(&lock) {
                let _ = fs::remove_file(directory.join(lock));
            }
        }
    }

    /// `script` running this package manager instead of npm, with laravel/installer's replacements:
    /// `npm` becomes the package manager, `npx` its runner, and a doubled `ppnpm` turns back into `pnpm`.
    pub fn rewrite_script(self, script: &str) -> String {
        script
            .replace("npm", self.name())
            .replace("npx", self.run_local_or_remote_command())
            .replace("ppnpm", "pnpm")
    }

    /// Rewrite the `package.json` scripts in `directory` to run this package manager instead of npm,
    /// leaving the file untouched when nothing changes.
    pub fn configure_package_scripts(self, directory: &Path) -> Result<()> {
        let path = directory.join("package.json");
        let Ok(json) = fs::read_to_string(&path) else {
            return Ok(());
        };
        let mut content: serde_json::Value = serde_json::from_str(&json)?;
        let Some(scripts) = content.get_mut("scripts").and_then(serde_json::Value::as_object_mut) else {
            return Ok(());
        };
        let mut changed = false;
        for script in scripts.values_mut() {
            if let Some(line) = script.as_str() {
                let rewritten = self.rewrite_script(line);
                if rewritten != line {
                    *script = rewritten.into();
                    changed = true;
                }
            }
        }
        if changed {
            write_json(&path, &content, indent_of(&json))?;
        }
        Ok(())
    }
}

/// The indent `json` uses for its first nested line, or four spaces.
fn indent_of(json: &str) -> String {
    json.lines()
        .nth(1)
        .map(|line| line[..line.len() - line.trim_start().len()].to_owned())
        .filter(|indent| !indent.is_empty())
        .unwrap_or_else(|| "    ".to_owned())
}

/// Write `content` as JSON indented with `indent`, with a trailing newline.
pub fn write_json(path: &Path, content: &serde_json::Value, indent: String) -> Result<()> {
    use serde::Serialize;
    let mut json = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(indent.as_bytes());
    content.serialize(&mut serde_json::Serializer::with_formatter(&mut json, formatter))?;
    json.push(b'\n');
    fs::write(path, json)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_match_laravel_installer() {
        let commands: Vec<_> = PackageManager::ALL
            .into_iter()
            .map(|manager| {
                (
                    manager.install_command(),
                    manager.build_command(),
                    manager.run_local_or_remote_command(),
                )
            })
            .collect();
        assert_eq!(
            commands,
            [
                (
                    "npm install --ignore-scripts".to_owned(),
                    "npm run build".to_owned(),
                    "npx"
                ),
                (
                    "yarn install --ignore-scripts".to_owned(),
                    "yarn build".to_owned(),
                    "npx"
                ),
                (
                    "pnpm install --ignore-scripts".to_owned(),
                    "pnpm build".to_owned(),
                    "pnpm dlx"
                ),
                (
                    "bun install --ignore-scripts".to_owned(),
                    "bun run build".to_owned(),
                    "bunx"
                ),
            ]
        );
    }

    #[test]
    fn lock_files_cover_every_package_manager_once() {
        let mut all: Vec<_> = PackageManager::ALL
            .into_iter()
            .flat_map(|manager| manager.lock_files().iter().copied())
            .collect();
        all.sort_unstable();
        let mut expected = PackageManager::ALL_LOCK_FILES.to_vec();
        expected.sort_unstable();
        assert_eq!(all, expected);
    }

    #[test]
    fn chosen_follows_laravel_installers_precedence() {
        let options = |npm, pnpm, bun, yarn| PackageManagerOptions { npm, pnpm, bun, yarn };
        assert_eq!(options(false, false, false, false).chosen(), None);
        assert_eq!(options(true, false, false, false).chosen(), Some(PackageManager::Npm));
        assert_eq!(options(true, false, false, true).chosen(), Some(PackageManager::Yarn));
        assert_eq!(options(true, false, true, true).chosen(), Some(PackageManager::Bun));
        assert_eq!(options(true, true, true, true).chosen(), Some(PackageManager::Pnpm));
    }

    #[test]
    fn detect_reads_lock_files_and_defaults_to_npm() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        assert_eq!(PackageManager::detect(path), PackageManager::Npm);
        fs::write(path.join("package-lock.json"), "{}").unwrap();
        assert_eq!(PackageManager::detect(path), PackageManager::Npm);
        fs::write(path.join("bun.lockb"), "").unwrap();
        assert_eq!(PackageManager::detect(path), PackageManager::Bun);
        fs::write(path.join("pnpm-lock.yaml"), "").unwrap();
        assert_eq!(PackageManager::detect(path), PackageManager::Pnpm);
        fs::write(path.join("yarn.lock"), "").unwrap();
        assert_eq!(PackageManager::detect(path), PackageManager::Yarn);
    }

    #[test]
    fn remove_other_lock_files_keeps_only_its_own() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path();
        for lock in PackageManager::ALL_LOCK_FILES {
            fs::write(path.join(lock), "").unwrap();
        }
        PackageManager::Bun.remove_other_lock_files(path);
        let mut left: Vec<_> = fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        left.sort_unstable();
        assert_eq!(left, ["bun.lock", "bun.lockb"]);
    }

    #[test]
    fn rewrite_script_replaces_npm_and_npx_like_laravel_installer() {
        let script = "npx concurrently \"npm run dev:server\" \"npm run dev:vite\"";
        assert_eq!(PackageManager::Npm.rewrite_script(script), script);
        assert_eq!(
            PackageManager::Bun.rewrite_script(script),
            "bunx concurrently \"bun run dev:server\" \"bun run dev:vite\""
        );
        assert_eq!(
            PackageManager::Pnpm.rewrite_script(script),
            "pnpm dlx concurrently \"pnpm run dev:server\" \"pnpm run dev:vite\""
        );
        assert_eq!(
            PackageManager::Yarn.rewrite_script(script),
            "npx concurrently \"yarn run dev:server\" \"yarn run dev:vite\""
        );
        // A script that already runs pnpm keeps running it...
        assert_eq!(PackageManager::Pnpm.rewrite_script("pnpm build"), "pnpm build");
    }

    #[test]
    fn configure_package_scripts_rewrites_only_scripts_and_keeps_the_indent() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("package.json");
        let original = "{\n  \"private\": true,\n  \"scripts\": {\n    \"dev\": \"npm run dev:vite\",\n    \"dev:vite\": \"vp dev\"\n  },\n  \"devDependencies\": {\n    \"npm-run-all\": \"^4.1.5\"\n  }\n}\n";
        fs::write(&path, original).unwrap();

        PackageManager::Npm.configure_package_scripts(directory.path()).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);

        PackageManager::Bun.configure_package_scripts(directory.path()).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            original.replace("\"npm run dev:vite\"", "\"bun run dev:vite\"")
        );
    }

    #[test]
    fn run_script_splits_the_run_command() {
        let arguments = |manager: PackageManager| {
            let command = manager.run_script("dev");
            let mut words = vec![command.get_program().to_string_lossy().into_owned()];
            words.extend(
                command
                    .get_args()
                    .map(|argument| argument.to_string_lossy().into_owned()),
            );
            words
        };
        assert_eq!(arguments(PackageManager::Bun), ["bun", "run", "dev"]);
        assert_eq!(arguments(PackageManager::Pnpm)[1..], ["dev"]);
        assert_eq!(arguments(PackageManager::Yarn)[1..], ["dev"]);
        assert_eq!(arguments(PackageManager::Npm)[1..], ["run", "dev"]);
    }
}
