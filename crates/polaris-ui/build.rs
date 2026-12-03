fn main() {
    let web = std::path::Path::new("../polaris-web/web");
    println!("cargo:rerun-if-changed={}", web.display());
    assert!(
        web.join("index.html").is_file(),
        "Frontend bundle missing; run scripts/build-web.sh from the repository root first"
    );
}
