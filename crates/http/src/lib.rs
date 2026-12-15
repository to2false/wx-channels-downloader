use reqwest::{Client, ClientBuilder, redirect::Policy};
use std::sync::Once;

pub fn builder() -> ClientBuilder {
    static TLS: Once = Once::new();
    TLS.call_once(|| {
        // rustls keeps the first provider installed in the process.
        let _ = rustls_graviola::default_provider().install_default();
    });
    Client::builder()
        .user_agent(concat!(
            "wx-channels-downloader/",
            env!("CARGO_PKG_VERSION")
        ))
        // Signed playback URLs must not be sent to redirect targets as Referer.
        .referer(false)
        .redirect(Policy::custom(|attempt| {
            let url = attempt.url();
            let downgrade =
                url.scheme() == "http" && attempt.previous().iter().any(|u| u.scheme() == "https");
            if attempt.previous().len() > 8
                || !matches!(url.scheme(), "http" | "https")
                || !url.username().is_empty()
                || url.password().is_some()
                || downgrade
            {
                attempt.error("不允许的下载重定向")
            } else {
                attempt.follow()
            }
        }))
}
