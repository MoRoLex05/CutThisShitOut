//! Bundles `resources/` (CSS and our own icons) into the binary as a GResource.

fn main() {
    glib_build_tools::compile_resources(
        &["resources"],
        "resources/resources.gresource.xml",
        "cts.gresource",
    );
}
