//! Embeds the application icon into the Windows executable.

#[path = "src/release_pin.rs"]
mod release_pin;

fn main() {
    println!("cargo:rerun-if-changed=src/release_pin.rs");
    println!("cargo:rerun-if-env-changed=AGENT_HUB_RELEASE_PUBLIC_KEY");
    if std::env::var("PROFILE").as_deref() == Ok("release")
        && std::env::var("AGENT_HUB_RELEASE_PUBLIC_KEY")
            .ok()
            .and_then(|hex| release_pin::parse_pin(&hex))
            .is_none()
    {
        eprintln!("release requires a valid AGENT_HUB_RELEASE_PUBLIC_KEY");
        std::process::exit(1);
    }
    println!("cargo:rerun-if-changed=../../assets/agent-hub.ico");
    #[cfg(windows)]
    {
        let mut resource = winresource::WindowsResource::new();
        resource.set_icon("../../assets/agent-hub.ico");
        if let Err(error) = resource.compile() {
            // A missing resource compiler must fail the build loudly, not ship without an icon.
            println!("cargo:warning=icon not embedded: {error}");
            std::process::exit(1);
        }
    }
}
