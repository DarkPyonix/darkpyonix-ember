//! Handing a URL to the OS's URL handler: the default browser for `http(s)`, JetBrains Gateway
//! for its links (SPEC `FR-D3`).

use std::io;
use std::process::Command;

use crate::os::{self, Os};

/// The argv that hands `url` to `os`'s URL handler.
pub fn command_for(os: Os, url: &str) -> Vec<String> {
    let argv: Vec<&str> = match os {
        Os::MacOs => vec!["open", url],
        // Not `cmd /c start`: cmd would split a Gateway link at its `&`s.
        Os::Windows => vec!["rundll32", "url.dll,FileProtocolHandler", url],
        _ => vec!["xdg-open", url],
    };
    argv.into_iter().map(String::from).collect()
}

/// The argv that hands `url` to this OS's URL handler.
pub fn command(url: &str) -> Vec<String> {
    command_for(os::current(), url)
}

/// Open `url` with the OS handler. Spawns and returns; does not wait for the handler.
pub fn url(url: &str) -> io::Result<()> {
    let argv = command(url);
    Command::new(&argv[0]).args(&argv[1..]).spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_d3_each_os_has_its_url_handler_and_the_url_is_one_argument() {
        let link = "jetbrains-gateway://connect#a=1&b=2";
        assert_eq!(command_for(Os::MacOs, link), ["open", link]);
        assert_eq!(
            command_for(Os::Windows, link),
            ["rundll32", "url.dll,FileProtocolHandler", link]
        );
        assert_eq!(command_for(Os::Linux, link), ["xdg-open", link]);
        assert_eq!(command_for(Os::Other, link), ["xdg-open", link]);
        assert_eq!(command("u"), command_for(os::current(), "u"));
        assert_eq!(command("u").last().map(String::as_str), Some("u"));
    }
}
