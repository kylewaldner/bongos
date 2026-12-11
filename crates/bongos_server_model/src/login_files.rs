//! Renderers for the files that start bongos at login. Each takes the path of the command line
//! client and the channel name, and returns the file's text.

use std::path::{Path, PathBuf};

/// The label of the macOS LaunchAgent for `channel`.
pub fn launch_agent_label(channel: &str) -> String {
    format!("rocks.bongos.{channel}")
}

/// The systemd user unit's file name, relative to `~/.config/systemd/user/`.
pub fn systemd_unit_file_name(channel: &str) -> String {
    format!("bongos-{channel}.service")
}

/// The XDG autostart entry's file name, relative to `~/.config/autostart/`.
pub fn autostart_file_name(channel: &str) -> String {
    format!("bongos-{channel}.desktop")
}

/// The LaunchAgent plist's path, relative to the home directory.
pub fn launch_agent_relative_path(channel: &str) -> PathBuf {
    Path::new("Library")
        .join("LaunchAgents")
        .join(format!("{}.plist", launch_agent_label(channel)))
}

/// The systemd user unit's path, relative to the home directory.
pub fn systemd_unit_relative_path(channel: &str) -> PathBuf {
    Path::new(".config")
        .join("systemd")
        .join("user")
        .join(systemd_unit_file_name(channel))
}

/// The XDG autostart entry's path, relative to the home directory.
pub fn autostart_relative_path(channel: &str) -> PathBuf {
    Path::new(".config")
        .join("autostart")
        .join(autostart_file_name(channel))
}

/// A systemd user unit that runs `<cli> --daemon`.
pub fn render_systemd_unit(cli: &Path, channel: &str) -> String {
    format!(
        "[Unit]\nDescription=bongos ({channel})\n\n[Service]\nType=forking\nExecStart={} --daemon\n\n[Install]\nWantedBy=default.target\n",
        systemd_quote(cli)
    )
}

/// An XDG autostart entry that runs `<cli> --daemon`.
pub fn render_autostart_entry(cli: &Path, channel: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=bongos ({channel})\nExec={} --daemon\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
        desktop_quote(cli)
    )
}

/// A macOS LaunchAgent plist that runs `<cli> --daemon` at login.
pub fn render_launch_agent(cli: &Path, channel: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n    <key>Label</key>\n    <string>{}</string>\n    <key>ProgramArguments</key>\n    <array>\n        <string>{}</string>\n        <string>--daemon</string>\n    </array>\n    <key>RunAtLoad</key>\n    <true/>\n</dict>\n</plist>\n",
        xml_escape(&launch_agent_label(channel)),
        xml_escape(&cli.to_string_lossy())
    )
}

fn systemd_quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    if text.contains(|c: char| c.is_whitespace() || c == '"' || c == '\\') {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        text.into_owned()
    }
}

fn desktop_quote(path: &Path) -> String {
    systemd_quote(path)
}

fn xml_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_files_render_cli_path_and_daemon_flag() {
        let cli = Path::new("/opt/bongos/bin/bongos");
        let unit = render_systemd_unit(cli, "stable");
        assert!(unit.contains("ExecStart=/opt/bongos/bin/bongos --daemon\n"));
        let desktop = render_autostart_entry(cli, "stable");
        assert!(desktop.contains("Exec=/opt/bongos/bin/bongos --daemon\n"));
        let plist = render_launch_agent(cli, "stable");
        assert!(plist.contains("<string>/opt/bongos/bin/bongos</string>"));
        assert!(plist.contains("<string>--daemon</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n    <true/>"));
        assert_eq!(systemd_unit_file_name("stable"), "bongos-stable.service");
    }
}
