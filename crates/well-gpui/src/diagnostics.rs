use serde_json::{json, Value};
use std::path::{Path, PathBuf};

const DIAGNOSTIC_SCHEMA_VERSION: u32 = 1;

pub fn startup_command_output(args: &[String]) -> Result<Option<String>, String> {
    let filtered: Vec<&str> = args
        .iter()
        .map(String::as_str)
        .filter(|argument| !argument.starts_with("-psn_"))
        .collect();

    match filtered.as_slice() {
        [] => Ok(None),
        ["--version" | "-V"] => Ok(Some(format!("Well {}", env!("CARGO_PKG_VERSION")))),
        ["--diagnose"] => serde_json::to_string_pretty(&diagnostic_report())
            .map(Some)
            .map_err(|error| format!("Could not serialize diagnostics: {error}")),
        ["--help" | "-h"] => Ok(Some(help_text().to_string())),
        ["--diagnose", ..] => Err("--diagnose does not accept additional arguments".to_string()),
        ["--peer-send", address, port, user, identity, known_hosts, source, destination] => {
            run_peer_send(
                address,
                port,
                user,
                identity,
                known_hosts,
                source,
                destination,
            )
            .map(Some)
        }
        ["--peer-receive", address, port, user, identity, known_hosts, source, destination] => {
            run_peer_receive(
                address,
                port,
                user,
                identity,
                known_hosts,
                source,
                destination,
            )
            .map(Some)
        }
        ["--peer-discover", seconds] => {
            let seconds = seconds
                .parse::<u64>()
                .ok()
                .filter(|seconds| (1..=15).contains(seconds))
                .ok_or("Discovery duration must be between 1 and 15 seconds")?;
            let candidates =
                well_ssh::peer::discover_peers(std::time::Duration::from_secs(seconds))?;
            let output = if candidates.is_empty() {
                "No LAN Well peers discovered. Candidates, when found, are untrusted.".into()
            } else {
                let mut output =
                    String::from("Untrusted LAN candidates (verify and pair before connecting):\n");
                for candidate in candidates {
                    use std::fmt::Write as _;
                    let _ = writeln!(
                        output,
                        "{}\t{}\t{}",
                        candidate.display_name, candidate.address, candidate.ssh_port
                    );
                }
                output
            };
            Ok(Some(output))
        }
        ["--peer-send" | "--peer-receive", ..] => Err(peer_transfer_usage().into()),
        ["--peer-discover", ..] => Err("Usage: Well --peer-discover SECONDS (1–15)".into()),
        _ => Ok(None),
    }
}

fn run_peer_send(
    address: &str,
    port: &str,
    user: &str,
    identity: &str,
    known_hosts: &str,
    source: &str,
    destination: &str,
) -> Result<String, String> {
    let address = parse_peer_address(address)?;
    let port = parse_peer_port(port)?;
    let connection = well_ssh::peer::PeerConnection {
        address,
        port,
        user,
        identity: Path::new(identity),
        known_hosts: Path::new(known_hosts),
    };
    well_ssh::peer::send_file(&connection, Path::new(source), Path::new(destination))?;
    Ok("File sent over the trusted SSH peer connection.".into())
}

fn run_peer_receive(
    address: &str,
    port: &str,
    user: &str,
    identity: &str,
    known_hosts: &str,
    source: &str,
    destination: &str,
) -> Result<String, String> {
    let address = parse_peer_address(address)?;
    let port = parse_peer_port(port)?;
    let connection = well_ssh::peer::PeerConnection {
        address,
        port,
        user,
        identity: Path::new(identity),
        known_hosts: Path::new(known_hosts),
    };
    well_ssh::peer::receive_file(&connection, Path::new(source), Path::new(destination))?;
    Ok("File received over the trusted SSH peer connection.".into())
}

fn parse_peer_address(value: &str) -> Result<std::net::IpAddr, String> {
    let address = value
        .parse()
        .map_err(|_| "Peer address must be a literal LAN IP address".to_string())?;
    if !well_ssh::peer::is_lan_address(address) {
        return Err("Peer address must be private, loopback, or link-local".into());
    }
    Ok(address)
}

fn parse_peer_port(value: &str) -> Result<u16, String> {
    let port = value
        .parse::<u16>()
        .map_err(|_| "Peer SSH port must be between 1 and 65535".to_string())?;
    if port == 0 {
        return Err("Peer SSH port must be between 1 and 65535".into());
    }
    Ok(port)
}

fn peer_transfer_usage() -> &'static str {
    "Usage: Well --peer-send IP PORT USER IDENTITY KNOWN_HOSTS LOCAL_FILE REMOTE_RELATIVE_PATH\n       Well --peer-receive IP PORT USER IDENTITY KNOWN_HOSTS REMOTE_RELATIVE_PATH LOCAL_FILE"
}

fn help_text() -> &'static str {
    "Well Terminal\n\nUsage: Well [--version | --diagnose | --help]\n       Well --peer-discover SECONDS\n       Well --peer-send IP PORT USER IDENTITY KNOWN_HOSTS LOCAL_FILE REMOTE_RELATIVE_PATH\n       Well --peer-receive IP PORT USER IDENTITY KNOWN_HOSTS REMOTE_RELATIVE_PATH LOCAL_FILE\n\n  --version       Print the application version without launching the UI.\n  --diagnose      Print a privacy-redacted JSON health report without launching the UI.\n  --peer-discover Find untrusted LAN candidates; this does not authorize connections.\n  --peer-send     Send one file through a pinned, authenticated LAN SSH connection.\n  --peer-receive  Receive one selected file through a pinned, authenticated LAN SSH connection.\n  --help          Print this help without launching the UI."
}

pub fn diagnostic_report() -> Value {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let executable = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("Well"));
    let config_path = well_config::ConfigStore::default_path().ok();
    let shell = std::env::var_os("SHELL").map(PathBuf::from);

    build_report(
        home.as_deref(),
        &executable,
        config_path.as_deref(),
        shell.as_deref(),
        environment_credential_present("GEMINI_API_KEY"),
        environment_credential_present("HF_TOKEN"),
    )
}

fn build_report(
    home: Option<&Path>,
    executable: &Path,
    config_path: Option<&Path>,
    shell: Option<&Path>,
    gemini_environment_credential: bool,
    hugging_face_environment_credential: bool,
) -> Value {
    let config = inspect_config(config_path, home);
    let executable_name = executable
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("Well");
    let is_macos_bundle = executable
        .to_string_lossy()
        .contains(".app/Contents/MacOS/");
    let generated_images = home
        .map(|path| path.join(".well").join("generated"))
        .unwrap_or_else(|| PathBuf::from("~/.well/generated"));

    json!({
        "schema_version": DIAGNOSTIC_SCHEMA_VERSION,
        "application": {
            "name": "Well",
            "version": env!("CARGO_PKG_VERSION"),
            "target_os": std::env::consts::OS,
            "target_arch": std::env::consts::ARCH,
            "executable": executable_name,
            "macos_app_bundle": is_macos_bundle,
        },
        "configuration": config,
        "runtime": {
            "shell_configured": shell.is_some(),
            "shell_available": shell.is_some_and(Path::is_file),
            "generated_images": redact_home(&generated_images, home),
        },
        "credentials": {
            "gemini_environment_present": gemini_environment_credential,
            "hugging_face_environment_present": hugging_face_environment_credential,
            "os_credential_store": "not inspected",
            "values_included": false,
        },
        "privacy": {
            "terminal_output_included": false,
            "command_history_included": false,
            "environment_values_included": false,
            "credential_values_included": false,
        }
    })
}

fn inspect_config(config_path: Option<&Path>, home: Option<&Path>) -> Value {
    let Some(path) = config_path else {
        return json!({
            "path": null,
            "status": "home unavailable",
            "legacy_credentials_present": false,
        });
    };

    let display_path = redact_home(path, home);
    if !path.exists() {
        return json!({
            "path": display_path,
            "status": "missing (defaults active)",
            "legacy_credentials_present": false,
        });
    }

    let data = match std::fs::read_to_string(path) {
        Ok(data) => data,
        Err(_) => {
            return json!({
                "path": display_path,
                "status": "unreadable",
                "legacy_credentials_present": false,
            });
        }
    };
    let legacy_credentials_present = serde_json::from_str::<Value>(&data)
        .map(|value| contains_non_empty_credential(&value))
        .unwrap_or(false);

    if toml::from_str::<well_config::Preferences>(&data).is_ok()
        || serde_json::from_str::<Value>(&data).is_ok()
    {
        json!({
            "path": display_path,
            "status": "valid",
            "schema_version": 2,
            "legacy_credentials_present": legacy_credentials_present,
        })
    } else {
        json!({
            "path": display_path,
            "status": "invalid",
            "legacy_credentials_present": legacy_credentials_present,
        })
    }
}

fn contains_non_empty_credential(value: &Value) -> bool {
    match value {
        Value::Object(values) => values.iter().any(|(key, value)| {
            (matches!(key.as_str(), "gemini_api_key" | "hf_token")
                && value
                    .as_str()
                    .is_some_and(|secret| !secret.trim().is_empty()))
                || contains_non_empty_credential(value)
        }),
        Value::Array(values) => values.iter().any(contains_non_empty_credential),
        _ => false,
    }
}

fn environment_credential_present(name: &str) -> bool {
    std::env::var(name)
        .map(|value| !value.trim().is_empty())
        .unwrap_or(false)
}

fn redact_home(path: &Path, home: Option<&Path>) -> String {
    if let Some(home) = home {
        if let Ok(relative) = path.strip_prefix(home) {
            if relative.as_os_str().is_empty() {
                return "$HOME".to_string();
            }
            return format!("$HOME/{}", relative.to_string_lossy());
        }
    }
    path.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_diagnostics_version_flag() {
        let args = vec!["--version".to_string()];
        let out = startup_command_output(&args).unwrap();
        assert!(out.is_some());
        assert!(out.unwrap().starts_with("Well "));
    }

    #[test]
    fn test_diagnostics_help_flag() {
        let args = vec!["--help".to_string()];
        let out = startup_command_output(&args).unwrap();
        assert!(out.is_some());
        assert!(out.unwrap().contains("Usage: Well"));
    }

    #[test]
    fn test_diagnostics_no_flag_returns_none() {
        let args: Vec<String> = vec![];
        let out = startup_command_output(&args).unwrap();
        assert!(out.is_none());
    }

    #[test]
    fn peer_transfer_cli_rejects_hostnames_and_public_addresses() {
        let args = [
            "--peer-send",
            "peer.example",
            "2222",
            "well",
            "identity",
            "known_hosts",
            "source",
            "share/file",
        ]
        .map(str::to_string);
        assert!(startup_command_output(&args)
            .unwrap_err()
            .contains("literal LAN IP"));

        let args = [
            "--peer-receive",
            "8.8.8.8",
            "2222",
            "well",
            "identity",
            "known_hosts",
            "share/file",
            "destination",
        ]
        .map(str::to_string);
        assert!(startup_command_output(&args)
            .unwrap_err()
            .contains("private, loopback, or link-local"));
    }

    #[test]
    fn peer_transfer_cli_rejects_incomplete_arguments() {
        let args = ["--peer-send", "192.168.1.20"].map(str::to_string);
        assert!(startup_command_output(&args)
            .unwrap_err()
            .starts_with("Usage: Well --peer-send"));
    }

    #[test]
    fn peer_discovery_duration_is_bounded_before_network_access() {
        let args = ["--peer-discover", "16"].map(str::to_string);
        assert!(startup_command_output(&args)
            .unwrap_err()
            .contains("between 1 and 15 seconds"));
    }

    #[test]
    fn test_diagnostics_home_redaction() {
        let home = Path::new("/Users/testuser");
        let subpath = Path::new("/Users/testuser/Library/Application Support/Well/settings.toml");
        let redacted = redact_home(subpath, Some(home));
        assert_eq!(
            redacted,
            "$HOME/Library/Application Support/Well/settings.toml"
        );
        assert!(!redacted.contains("testuser"));

        let exact_home = Path::new("/Users/testuser");
        assert_eq!(redact_home(exact_home, Some(home)), "$HOME");
    }
}
