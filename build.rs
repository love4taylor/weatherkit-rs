use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

fn git(args: &[&str]) -> Option<Vec<u8>> {
    let output = Command::new("git")
        .arg("--no-optional-locks")
        .args(args)
        .output()
        .ok()?;
    output.status.success().then_some(output.stdout)
}

fn git_version() -> Option<String> {
    // A source archive may be unpacked inside an unrelated repository.
    if !Path::new(".git").exists() {
        return None;
    }
    let head = String::from_utf8(git(&["rev-parse", "--short", "HEAD"])?).ok()?;
    let mut version = head.trim().to_owned();
    if !git(&["status", "--porcelain=v1", "--untracked-files=normal"])?.is_empty() {
        version.push_str("-dirty");
    }
    Some(version)
}

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    // Keep this path absent to check Git on every build, including changes
    // to the index, new untracked files and the appearance of .git itself.
    let trigger = out.join("git-state");
    println!("cargo::rerun-if-changed={}", trigger.display());
    let version = git_version().unwrap_or_else(|| "unknown".to_owned());
    println!("cargo::rustc-env=WEATHERKIT_VERSION={version}");

    for file in ["home.html", "home.css", "home.js", "route-bootstrap.js"] {
        let path = format!("assets/{file}");
        let source = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
        let (name, extension) = file.rsplit_once('.').unwrap();
        let minified = match extension {
            "html" => minifier::html::minify(&source),
            "css" => minifier::css::minify(&source)
                .unwrap_or_else(|error| panic!("{path}: {error}"))
                .to_string(),
            "js" => minifier::js::minify(&source)
                .unwrap_or_else(|error| panic!("{path}: {error}"))
                .to_string(),
            _ => unreachable!(),
        };
        fs::write(out.join(format!("{name}.min.{extension}")), minified).unwrap();
    }
}
