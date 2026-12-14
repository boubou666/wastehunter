//! Knowledge base: directories that are typically regenerable waste, with a
//! baseline "danger" (0 = delete freely, 100 = you will probably regret it).

use std::collections::HashMap;
use std::path::Path;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub enum Category {
    AgentData,
    Dependencies,
    BuildOutput,
    Caches,
    Models,
    Experiments,
    Temp,
    Logs,
}

impl Category {
    pub const ALL: [Category; 8] = [
        Category::AgentData,
        Category::Dependencies,
        Category::BuildOutput,
        Category::Caches,
        Category::Models,
        Category::Experiments,
        Category::Temp,
        Category::Logs,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::AgentData => "AI agent data",
            Category::Dependencies => "Dependencies",
            Category::BuildOutput => "Build output",
            Category::Caches => "Caches",
            Category::Models => "Downloaded models",
            Category::Experiments => "ML experiments",
            Category::Temp => "Temporary files",
            Category::Logs => "Logs & dumps",
        }
    }
}

pub struct Rule {
    pub name: &'static str,
    pub category: Category,
    /// Trailing path components (lowercase) the directory must end with.
    pub path: &'static [&'static str],
    /// If non-empty, at least one of these names must exist next to the directory.
    pub sibling_any: &'static [&'static str],
    /// If non-empty, at least one of these must exist inside the directory.
    pub inner_any: &'static [&'static str],
    pub danger: u8,
    pub why: &'static str,
    pub regen: &'static str,
}

const fn r(
    name: &'static str,
    category: Category,
    path: &'static [&'static str],
    danger: u8,
    why: &'static str,
    regen: &'static str,
) -> Rule {
    Rule { name, category, path, sibling_any: &[], inner_any: &[], danger, why, regen }
}

const fn with_sibling(mut rule: Rule, s: &'static [&'static str]) -> Rule {
    rule.sibling_any = s;
    rule
}

const fn with_inner(mut rule: Rule, s: &'static [&'static str]) -> Rule {
    rule.inner_any = s;
    rule
}

use Category::*;

const PY_PROJECT: &[&str] = &["pyproject.toml", "requirements.txt", "setup.py", "setup.cfg", "pipfile", "poetry.lock", "uv.lock"];
const BUILD_PROJECT: &[&str] = &[
    "package.json", "pyproject.toml", "setup.py", "cmakelists.txt", "build.gradle", "build.gradle.kts",
    "pom.xml", "makefile", "cargo.toml", "go.mod", "tsconfig.json",
];

pub static RULES: &[Rule] = &[
    // ---- AI agent data -------------------------------------------------
    r("Claude Code transcripts", AgentData, &[".claude", "projects"], 40,
      "Conversation history of Claude Code sessions. Deleting it loses the ability to resume/search old sessions.",
      "Not regenerable"),
    r("Claude Code worktrees", AgentData, &[".claude", "worktrees"], 60,
      "Git worktrees created by agents. May hold uncommitted or unpushed work: check before deleting.",
      "Recreated by the agent; unpushed work is lost"),
    r("Claude Code file history", AgentData, &[".claude", "file-history"], 25,
      "Per-session file snapshots used for undo/rewind.", "Not regenerable (only needed to rewind old sessions)"),
    r("Claude Code shell snapshots", AgentData, &[".claude", "shell-snapshots"], 4,
      "Shell environment snapshots, recreated every session.", "Recreated automatically"),
    r("Claude Code todos", AgentData, &[".claude", "todos"], 8, "Old per-session task lists.", "Recreated automatically"),
    r("Claude Code caches", AgentData, &[".claude", "statsig"], 4, "Feature-flag / telemetry cache.", "Recreated automatically"),
    r("Claude Code paste/image cache", AgentData, &[".claude", "paste-cache"], 5, "Pasted content cache.", "Recreated automatically"),
    r("Claude Code image cache", AgentData, &[".claude", "image-cache"], 5, "Pasted image cache.", "Recreated automatically"),
    r("Claude Code debug logs", AgentData, &[".claude", "debug"], 5, "Debug logs.", "Recreated automatically"),
    r("Claude Code telemetry", AgentData, &[".claude", "telemetry"], 5, "Queued telemetry events.", "Recreated automatically"),
    r("Codex sessions", AgentData, &[".codex", "sessions"], 40, "OpenAI Codex CLI session history.", "Not regenerable"),
    r("Codex logs", AgentData, &[".codex", "log"], 8, "Codex CLI logs.", "Recreated automatically"),
    r("Gemini CLI temp", AgentData, &[".gemini", "tmp"], 12, "Gemini CLI scratch/session data.", "Recreated automatically"),
    r("Continue index", AgentData, &[".continue", "index"], 10, "Code index used by the Continue extension.", "Re-indexed automatically"),
    // ---- Dependencies --------------------------------------------------
    with_sibling(r("node_modules", Dependencies, &["node_modules"], 12,
      "Installed npm packages for a project.", "npm/pnpm/yarn install"), &["package.json"]),
    with_inner(r("Python virtualenv", Dependencies, &[".venv"], 15,
      "Python virtual environment. Packages can be reinstalled (unless pinned versions are no longer available).",
      "Recreate venv + pip install -r requirements.txt"), &["pyvenv.cfg"]),
    with_inner(r("Python virtualenv", Dependencies, &["venv"], 15,
      "Python virtual environment.", "Recreate venv + pip install"), &["pyvenv.cfg"]),
    with_inner(r("Python virtualenv", Dependencies, &["env"], 18,
      "Python virtual environment.", "Recreate venv + pip install"), &["pyvenv.cfg"]),
    with_sibling(r("CocoaPods", Dependencies, &["pods"], 15, "Installed CocoaPods.", "pod install"), &["podfile"]),
    r("tox/nox envs", Dependencies, &[".tox"], 8, "Test environments.", "Recreated by tox"),
    r("nox envs", Dependencies, &[".nox"], 8, "Test environments.", "Recreated by nox"),
    with_sibling(r("Gradle project cache", Dependencies, &[".gradle"], 10, "Project-local Gradle cache.", "Rebuilt by Gradle"),
        &["build.gradle", "build.gradle.kts", "settings.gradle", "settings.gradle.kts"]),
    with_sibling(r("Dart tool cache", Dependencies, &[".dart_tool"], 10, "Dart/Flutter tooling cache.", "dart pub get"), &["pubspec.yaml"]),
    r("Terraform providers", Dependencies, &[".terraform"], 20, "Downloaded providers/modules.", "terraform init"),
    // ---- Build output --------------------------------------------------
    with_sibling(r("Rust target", BuildOutput, &["target"], 10,
      "Rust build artifacts. Often several GB; rebuilt on next cargo build.", "cargo build"), &["cargo.toml"]),
    with_sibling(r("Maven target", BuildOutput, &["target"], 12, "Maven build output.", "mvn package"), &["pom.xml"]),
    r("Next.js build", BuildOutput, &[".next"], 8, "Next.js build cache/output.", "next build / next dev"),
    r("Nuxt build", BuildOutput, &[".nuxt"], 8, "Nuxt build cache/output.", "nuxt build / dev"),
    r("SvelteKit build", BuildOutput, &[".svelte-kit"], 8, "SvelteKit build output.", "vite build / dev"),
    r("Turborepo cache", BuildOutput, &[".turbo"], 6, "Turborepo cache.", "Rebuilt automatically"),
    r("Parcel cache", BuildOutput, &[".parcel-cache"], 6, "Parcel bundler cache.", "Rebuilt automatically"),
    r("Expo cache", BuildOutput, &[".expo"], 8, "Expo cache.", "Rebuilt automatically"),
    r("Xcode DerivedData", BuildOutput, &["deriveddata"], 10, "Xcode build products and indexes.", "Rebuilt by Xcode"),
    with_sibling(r("dist folder", BuildOutput, &["dist"], 35,
      "Distribution output. Usually regenerable, but may hold release artifacts you want to keep.", "Re-run the project build"),
      BUILD_PROJECT),
    with_sibling(r("build folder", BuildOutput, &["build"], 35,
      "Build output. Usually regenerable, but may hold artifacts you want to keep.", "Re-run the project build"),
      BUILD_PROJECT),
    with_sibling(r("coverage reports", BuildOutput, &["coverage"], 8, "Test coverage reports.", "Re-run tests with coverage"),
      &["package.json", "pyproject.toml"]),
    r("nyc output", BuildOutput, &[".nyc_output"], 5, "Coverage data.", "Re-run tests with coverage"),
    // ---- Caches (per project) -----------------------------------------
    r("Python bytecode", Caches, &["__pycache__"], 2, "Compiled Python bytecode.", "Recreated on next import"),
    r("pytest cache", Caches, &[".pytest_cache"], 3, "pytest cache.", "Recreated by pytest"),
    r("mypy cache", Caches, &[".mypy_cache"], 3, "mypy cache.", "Recreated by mypy"),
    r("ruff cache", Caches, &[".ruff_cache"], 3, "ruff cache.", "Recreated by ruff"),
    r("Hypothesis data", Caches, &[".hypothesis"], 5, "Hypothesis example database.", "Recreated by tests"),
    r("Jupyter checkpoints", Caches, &[".ipynb_checkpoints"], 15, "Notebook autosave copies; may contain unsaved work.", "Not regenerable"),
    r("Angular cache", Caches, &[".angular"], 6, "Angular CLI cache.", "Recreated automatically"),
    // ---- Caches (global) ----------------------------------------------
    r("pip cache", Caches, &[".cache", "pip"], 4, "Downloaded Python wheels.", "Re-downloaded on demand"),
    r("pip cache (Windows)", Caches, &["pip", "cache"], 4, "Downloaded Python wheels.", "Re-downloaded on demand"),
    r("uv cache", Caches, &[".cache", "uv"], 5, "uv package cache.", "Re-downloaded on demand"),
    r("uv cache (Windows)", Caches, &["uv", "cache"], 5, "uv package cache.", "Re-downloaded on demand"),
    r("npm cache", Caches, &[".npm", "_cacache"], 4, "npm download cache.", "Re-downloaded on demand"),
    r("npm cache (Windows)", Caches, &["npm-cache"], 4, "npm download cache.", "Re-downloaded on demand"),
    r("Yarn cache", Caches, &[".cache", "yarn"], 5, "Yarn download cache.", "Re-downloaded on demand"),
    r("Yarn cache (Windows)", Caches, &["yarn", "cache"], 5, "Yarn download cache.", "Re-downloaded on demand"),
    r("pnpm store", Caches, &["pnpm-store"], 10, "Shared pnpm package store. Projects hard-link to it.", "pnpm install"),
    r("pnpm store", Caches, &[".pnpm-store"], 10, "Shared pnpm package store. Projects hard-link to it.", "pnpm install"),
    r("Cargo registry", Caches, &[".cargo", "registry"], 12, "Downloaded crates and indexes.", "Re-downloaded by cargo"),
    r("Cargo git checkouts", Caches, &[".cargo", "git"], 15, "Git dependencies checked out by cargo.", "Re-fetched by cargo"),
    r("Gradle caches", Caches, &[".gradle", "caches"], 10, "Global Gradle dependency cache.", "Re-downloaded by Gradle"),
    r("Maven repository", Caches, &[".m2", "repository"], 15, "Local Maven repository.", "Re-downloaded by Maven"),
    r("NuGet packages", Caches, &[".nuget", "packages"], 18, "NuGet global packages.", "dotnet restore"),
    r("Go build cache", Caches, &[".cache", "go-build"], 5, "Go build cache.", "Rebuilt automatically"),
    r("Go build cache (Windows)", Caches, &["go-build"], 5, "Go build cache.", "Rebuilt automatically"),
    r("Playwright browsers", Caches, &["ms-playwright"], 10, "Browsers downloaded for Playwright.", "npx playwright install"),
    r("Puppeteer browsers", Caches, &[".cache", "puppeteer"], 10, "Browsers downloaded for Puppeteer.", "Re-downloaded on demand"),
    r("Selenium drivers", Caches, &[".cache", "selenium"], 5, "Downloaded webdrivers.", "Re-downloaded on demand"),
    r("Electron cache", Caches, &[".cache", "electron"], 8, "Downloaded Electron binaries.", "Re-downloaded on demand"),
    r("Electron cache (Windows)", Caches, &["electron", "cache"], 8, "Downloaded Electron binaries.", "Re-downloaded on demand"),
    r("node-gyp cache", Caches, &[".cache", "node-gyp"], 5, "Node headers.", "Re-downloaded on demand"),
    r("Conda packages", Caches, &[".conda", "pkgs"], 10, "Conda package cache.", "Re-downloaded on demand"),
    r("macOS user caches", Caches, &["library", "caches"], 30, "App caches; apps rebuild them, but may be slow afterwards.", "Rebuilt by apps"),
    // ---- Models --------------------------------------------------------
    r("Hugging Face cache", Models, &[".cache", "huggingface"], 30,
      "Downloaded model weights and datasets. Re-downloadable but can be very large/slow, and gated models may need access again.",
      "Re-downloaded on demand"),
    r("PyTorch hub cache", Models, &[".cache", "torch"], 28, "Downloaded PyTorch weights.", "Re-downloaded on demand"),
    r("Whisper models", Models, &[".cache", "whisper"], 25, "Downloaded speech models.", "Re-downloaded on demand"),
    r("Ollama models", Models, &[".ollama", "models"], 45,
      "Locally pulled LLMs. You chose to pull them; re-pulling costs bandwidth.", "ollama pull <model>"),
    r("LM Studio models", Models, &[".lmstudio", "models"], 48,
      "Models downloaded in LM Studio. May include models that are no longer available.", "Re-download in LM Studio"),
    r("LM Studio models (cache)", Models, &[".cache", "lm-studio", "models"], 48,
      "Models downloaded in LM Studio.", "Re-download in LM Studio"),
    // ---- ML experiments ------------------------------------------------
    r("Lightning logs", Experiments, &["lightning_logs"], 25, "PyTorch Lightning logs and checkpoints; checkpoints may be your only trained weights.", "Re-train"),
    r("Weights & Biases runs", Experiments, &["wandb"], 22, "Local W&B run files (usually also synced online).", "Re-sync not possible once deleted"),
    r("MLflow runs", Experiments, &["mlruns"], 35, "Local MLflow experiment tracking data.", "Not regenerable"),
    // ---- Temp ----------------------------------------------------------
    r("Windows user temp", Temp, &["appdata", "local", "temp"], 18, "User temporary files. Files in use are skipped by the OS.", "Recreated by apps"),
    r("Trash (Linux)", Temp, &[".local", "share", "trash"], 5, "Files already deleted by you.", "Not regenerable (already deleted)"),
    r("Trash (macOS)", Temp, &[".trash"], 5, "Files already deleted by you.", "Not regenerable (already deleted)"),
];

pub struct RuleIndex {
    by_last: HashMap<&'static str, Vec<&'static Rule>>,
}

impl RuleIndex {
    pub fn new() -> Self {
        let mut by_last: HashMap<&'static str, Vec<&'static Rule>> = HashMap::new();
        for rule in RULES {
            by_last.entry(rule.path[rule.path.len() - 1]).or_default().push(rule);
        }
        Self { by_last }
    }

    /// `siblings` are the lowercase names present in the parent directory.
    pub fn find(
        &self,
        dir: &Path,
        lower_name: &str,
        siblings: &dyn Fn(&str) -> bool,
    ) -> Option<&'static Rule> {
        let cands = self.by_last.get(lower_name)?;
        for rule in cands {
            if rule.path.len() > 1 && !path_ends_with(dir, rule.path) {
                continue;
            }
            if !rule.sibling_any.is_empty() && !rule.sibling_any.iter().any(|s| siblings(s)) {
                continue;
            }
            if !rule.inner_any.is_empty() && !rule.inner_any.iter().any(|f| dir.join(f).exists()) {
                continue;
            }
            return Some(rule);
        }
        None
    }
}

fn path_ends_with(dir: &Path, tail: &[&str]) -> bool {
    let mut comps = dir.components().rev();
    for want in tail.iter().rev() {
        match comps.next() {
            Some(c) if c.as_os_str().to_string_lossy().to_lowercase() == *want => {}
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_node_modules_only_with_package_json() {
        let idx = RuleIndex::new();
        let p = Path::new("/home/u/proj/node_modules");
        assert!(idx.find(p, "node_modules", &|n| n == "package.json").is_some());
        assert!(idx.find(p, "node_modules", &|_| false).is_none());
    }

    #[test]
    fn matches_suffix_rules() {
        let idx = RuleIndex::new();
        let p = Path::new("/home/u/.cache/huggingface");
        assert_eq!(idx.find(p, "huggingface", &|_| false).unwrap().name, "Hugging Face cache");
        assert!(idx.find(Path::new("/home/u/huggingface"), "huggingface", &|_| false).is_none());
    }

    #[test]
    fn rust_target_needs_cargo_toml() {
        let idx = RuleIndex::new();
        let p = Path::new("/x/proj/target");
        assert!(idx.find(p, "target", &|n| n == "cargo.toml").is_some());
        assert!(idx.find(p, "target", &|_| false).is_none());
    }
}
