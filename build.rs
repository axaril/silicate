use std::io;

fn main() -> io::Result<()> {
    built::write_built_file().expect("Failed to acquire build-time information");

    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winres::WindowsResource::new()
            .set_icon("assets/favicon.ico")
            .compile()?;
    }
    Ok(())
}
