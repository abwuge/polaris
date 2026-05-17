fn main() {
    // Single source of truth for UI shared with polaris-ui.
    slint_build::compile("../polaris-ui/ui/main.slint").expect("compile slint");
    println!("cargo:rerun-if-changed=../polaris-ui/ui/main.slint");
}
