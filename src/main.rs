use nsh_platform_macos as platform;

fn main() -> impl std::process::Termination {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--proxy-guard")) {
        if let Err(error) = proxy_manager::run_guard() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }
    platform::run_app(
        platform::AppSource::Rust(platform::Root::of::<channels_downloader::App>()),
        platform::AppOptions {
            title: "视频号下载器".into(),
            size: (980, 650),
            ..Default::default()
        },
    )
}
