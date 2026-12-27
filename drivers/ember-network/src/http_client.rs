//! The HTTP client builder of calls that may go to this computer (SPEC `FR-S11`, #1537).
//!
//! reqwest takes a proxy from `HTTP_PROXY` and makes no exception for loopback, and a proxy
//! receives a plain `http` request whole, its `Authorization` header included. Ember's server and
//! the DarkPyonix manager are called that way on the same computer, so a loopback address is
//! always dialed directly. Any other address keeps the user's proxy.

/// True when `url` names this computer: `localhost`, a name under it, `127.0.0.0/8` or `::1`.
pub fn is_loopback(url: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else { return false };
    let Some(host) = url.host_str() else { return false };
    let host = host.trim_start_matches('[').trim_end_matches(']').trim_end_matches('.');
    match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.to_canonical().is_loopback(),
        Err(_) => host == "localhost" || host.ends_with(".localhost"),
    }
}

/// A client builder for requests to `url`: with no proxy when it [`is_loopback`].
pub fn builder(url: &str) -> reqwest::ClientBuilder {
    let builder = reqwest::Client::builder();
    if is_loopback(url) {
        builder.no_proxy()
    } else {
        builder
    }
}

/// [`builder`]'s client with no other setting.
pub fn client(url: &str) -> reqwest::Result<reqwest::Client> {
    builder(url).build()
}

#[cfg(test)]
mod tests {
    use super::is_loopback;

    #[test]
    fn fr_s11_loopback_addresses_are_recognised() {
        for url in [
            "http://127.0.0.1:8740",
            "http://127.9.8.7/api",
            "http://[::1]:8740/",
            "http://[::ffff:127.0.0.1]/",
            "http://localhost:1/x",
            "HTTP://LOCALHOST/",
            "http://localhost./",
            "https://hub.localhost/",
        ] {
            assert!(is_loopback(url), "{url}");
        }
        for url in [
            "http://192.168.0.7:8740",
            "http://127.0.0.1.example.com/",
            "http://localhost.example.com/",
            "http://notlocalhost/",
            "http://localhost@example.com/",
            "https://api.darkpyonix.dev",
            "peer:abc",
            "",
        ] {
            assert!(!is_loopback(url), "{url}");
        }
    }
}
