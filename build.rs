use std::{env, fs, path::PathBuf};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for file in [
        "home.html",
        "home.css",
        "docs.css",
        "home.js",
        "route-bootstrap.js",
    ] {
        let path = format!("assets/{file}");
        println!("cargo::rerun-if-changed={path}");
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
