//! LAN-only, explicitly pinned SSH peer file transfers.
//!
//! The transport is OpenSSH's encrypted subsystem channel. It is intentionally
//! separate from terminal commands and only accepts literal private/link-local
//! IP addresses; host-key trust is the user's existing `known_hosts` entry.
use base64::{engine::general_purpose, Engine as _};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub const TRANSFER_SUBSYSTEM: &str = "well-file-transfer-v1";
pub const MAX_TRANSFER_BYTES: u64 = 32 * 1024 * 1024;
const MAX_REQUEST_BYTES: usize = 4096;
const DISCOVERY_GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 42, 99);
const DISCOVERY_PORT: u16 = 49_273;
const DISCOVERY_QUERY: &[u8] = b"WELL-DISCOVER 1";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerCandidate {
    pub address: IpAddr,
    pub ssh_port: u16,
    pub display_name: String,
}

#[derive(Clone, Copy, Debug)]
pub struct PeerConnection<'a> {
    pub address: IpAddr,
    pub port: u16,
    pub user: &'a str,
    pub identity: &'a Path,
    pub known_hosts: &'a Path,
}

/// Explicit opt-in UDP multicast responder. It announces only a candidate
/// address and SSH port; it does not authenticate, pair, or accept connections.
pub struct PeerDiscoveryService {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PeerDiscoveryService {
    pub fn start(ssh_port: u16, display_name: &str) -> Result<Self, String> {
        if ssh_port == 0 {
            return Err("SSH port must be between 1 and 65535".into());
        }
        let display_name = sanitize_display_name(display_name)?;
        let socket = UdpSocket::bind(("0.0.0.0", DISCOVERY_PORT))
            .map_err(|e| format!("LAN peer discovery bind failed: {e}"))?;
        socket
            .join_multicast_v4(&DISCOVERY_GROUP, &Ipv4Addr::UNSPECIFIED)
            .map_err(|e| format!("LAN peer multicast join failed: {e}"))?;
        socket
            .set_nonblocking(true)
            .map_err(|e| format!("LAN peer discovery setup failed: {e}"))?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_thread = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut buffer = [0; 128];
            while !stop_thread.load(Ordering::Acquire) {
                match socket.recv_from(&mut buffer) {
                    Ok((length, sender))
                        if &buffer[..length] == DISCOVERY_QUERY && is_lan_address(sender.ip()) =>
                    {
                        let response = format!("WELL-PEER/1 {ssh_port} {display_name}");
                        let _ = socket.send_to(response.as_bytes(), sender);
                    }
                    Ok(_) => {}
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(40));
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(100)),
                }
            }
        });
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}

impl Drop for PeerDiscoveryService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Discover untrusted LAN candidates for at most 15 seconds. The returned list
/// is informational only and must never be treated as trusted.
pub fn discover_peers(timeout: Duration) -> Result<Vec<PeerCandidate>, String> {
    if timeout.is_zero() || timeout > Duration::from_secs(15) {
        return Err("Discovery duration must be between 1 and 15 seconds".into());
    }
    let socket = UdpSocket::bind(("0.0.0.0", 0))
        .map_err(|e| format!("LAN peer discovery socket failed: {e}"))?;
    socket
        .set_multicast_ttl_v4(1)
        .map_err(|e| format!("LAN peer discovery setup failed: {e}"))?;
    socket
        .set_read_timeout(Some(Duration::from_millis(100)))
        .map_err(|e| format!("LAN peer discovery setup failed: {e}"))?;

    let until = Instant::now() + timeout;
    let destination = SocketAddr::new(DISCOVERY_GROUP.into(), DISCOVERY_PORT);
    let mut next_query = Instant::now();
    let mut buffer = [0; 256];
    let mut candidates = Vec::new();
    while Instant::now() < until {
        if Instant::now() >= next_query {
            socket
                .send_to(DISCOVERY_QUERY, destination)
                .map_err(|e| format!("LAN peer discovery request failed: {e}"))?;
            next_query = Instant::now() + Duration::from_secs(1);
        }
        match socket.recv_from(&mut buffer) {
            Ok((length, sender)) => {
                if let Some(candidate) = parse_candidate(&buffer[..length], sender.ip()) {
                    if !candidates.iter().any(|known: &PeerCandidate| {
                        known.address == candidate.address && known.ssh_port == candidate.ssh_port
                    }) {
                        candidates.push(candidate);
                    }
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(error) => return Err(format!("LAN peer discovery receive failed: {error}")),
        }
    }
    Ok(candidates)
}

fn parse_candidate(payload: &[u8], address: IpAddr) -> Option<PeerCandidate> {
    if !is_lan_address(address) || payload.len() > 128 {
        return None;
    }
    let text = std::str::from_utf8(payload).ok()?;
    let mut fields = text.split_whitespace();
    if fields.next()? != "WELL-PEER/1" {
        return None;
    }
    let ssh_port = fields
        .next()?
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)?;
    let display_name = fields.next()?;
    if fields.next().is_some()
        || display_name.len() > 40
        || display_name.is_empty()
        || !display_name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return None;
    }
    Some(PeerCandidate {
        address,
        ssh_port,
        display_name: display_name.to_string(),
    })
}

fn sanitize_display_name(value: &str) -> Result<String, String> {
    let name: String = value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(40)
        .collect();
    if name.is_empty() {
        return Err("Peer discovery name must contain letters or digits".into());
    }
    Ok(name)
}

pub fn is_lan_address(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

pub fn is_lan_bind_address(address: IpAddr) -> bool {
    matches!(address, IpAddr::V4(ip) if ip.is_private() || ip.is_link_local())
}

pub fn trusted_peer_id(address: IpAddr, port: u16, user: &str) -> String {
    let input = format!("{address}|{port}|{user}");
    let digest = ring::digest::digest(&ring::digest::SHA256, input.as_bytes());
    let suffix: String = digest.as_ref()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("peer-{suffix}")
}

pub fn verify_pinned_host_key_file(
    address: IpAddr,
    port: u16,
    expected_fingerprint: &str,
    known_hosts_file: &Path,
) -> Result<(), String> {
    let metadata = fs::symlink_metadata(known_hosts_file)
        .map_err(|error| format!("Cannot inspect pinned host-key file: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_file() || metadata.len() > 4096 {
        return Err("Pinned host-key file must be a small, regular, non-symlink file".into());
    }
    if let Some(parent) = known_hosts_file.parent() {
        verify_private_directory(parent)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("Pinned host-key file must be owner-only".into());
        }
    }
    let content = fs::read_to_string(known_hosts_file)
        .map_err(|error| format!("Cannot read pinned host-key file: {error}"))?;
    let mut lines = content.lines();
    let line = lines
        .next()
        .ok_or_else(|| "Pinned host-key file is empty".to_string())?;
    if lines.next().is_some() {
        return Err("Pinned host-key file must contain one host key only".into());
    }
    let fields: Vec<_> = line.split_whitespace().collect();
    let host = if port == 22 {
        address.to_string()
    } else {
        format!("[{address}]:{port}")
    };
    if fields.len() != 3 || fields[0] != host {
        return Err("Pinned host-key entry does not match the trusted peer endpoint".into());
    }
    let key = general_purpose::STANDARD
        .decode(fields[2])
        .map_err(|_| "Pinned host-key entry is malformed".to_string())?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &key);
    let fingerprint = format!(
        "SHA256:{}",
        general_purpose::STANDARD_NO_PAD.encode(digest.as_ref())
    );
    if fingerprint != expected_fingerprint {
        return Err("Pinned host-key file no longer matches the trusted fingerprint".into());
    }
    Ok(())
}

/// Fetches the candidate host key and pins it only when its SHA-256
/// fingerprint exactly matches the value the user verified out of band.
pub fn pin_peer_host_key(
    address: IpAddr,
    port: u16,
    expected_fingerprint: &str,
    known_hosts_file: &Path,
) -> Result<String, String> {
    validate_remote(address, "peer", port)?;
    if !known_hosts_file.is_absolute()
        || !expected_fingerprint.starts_with("SHA256:")
        || expected_fingerprint.len() != 50
        || !expected_fingerprint[7..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='))
    {
        return Err("Enter the verified OpenSSH SHA256 host-key fingerprint".into());
    }

    let output = Command::new("ssh-keyscan")
        .args(["-T", "5", "-p"])
        .arg(port.to_string())
        .args(["-t", "ed25519,ecdsa,rsa"])
        .arg(address.to_string())
        .output()
        .map_err(|error| format!("Could not start ssh-keyscan: {error}"))?;
    if !output.status.success() && output.stdout.is_empty() {
        return Err("Could not retrieve the peer SSH host key".into());
    }

    let mut matched = None;
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let fields: Vec<_> = line.split_whitespace().collect();
        if fields.len() < 3 || fields[0].starts_with('#') {
            continue;
        }
        let key = general_purpose::STANDARD
            .decode(fields[2])
            .map_err(|_| "ssh-keyscan returned a malformed host key".to_string())?;
        if key.is_empty() {
            continue;
        }
        let digest = ring::digest::digest(&ring::digest::SHA256, &key);
        let fingerprint = format!(
            "SHA256:{}",
            general_purpose::STANDARD_NO_PAD.encode(digest.as_ref())
        );
        if fingerprint == expected_fingerprint {
            matched = Some(format!("{} {}", fields[1], fields[2]));
            break;
        }
    }
    let Some(key_line) = matched else {
        return Err(
            "The live host key did not match the fingerprint you verified out of band".into(),
        );
    };

    let host = if port == 22 {
        address.to_string()
    } else {
        format!("[{address}]:{port}")
    };
    let parent = known_hosts_file
        .parent()
        .ok_or_else(|| "Pinned host-key path must have a parent directory".to_string())?;
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder
        .create(parent)
        .map_err(|error| format!("Cannot create peer key directory: {error}"))?;
    verify_private_directory(parent)?;

    if let Ok(metadata) = fs::symlink_metadata(known_hosts_file) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err("Pinned host-key file must be a regular, non-symlink file".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if metadata.permissions().mode() & 0o077 != 0 {
                return Err("Pinned host-key file must be owner-only".into());
            }
        }
        let existing = fs::read_to_string(known_hosts_file)
            .map_err(|error| format!("Cannot read pinned host-key file: {error}"))?;
        let entry = format!("{host} {key_line}\n");
        if existing == entry {
            return Ok(expected_fingerprint.to_string());
        }
        return Err(
            "A different host key is already pinned; remove the peer before re-pairing".into(),
        );
    }

    let mut temp = tempfile::NamedTempFile::new_in(parent)
        .map_err(|error| format!("Cannot create pinned host-key file: {error}"))?;
    writeln!(temp, "{host} {key_line}")
        .map_err(|error| format!("Cannot write pinned host key: {error}"))?;
    temp.as_file()
        .sync_all()
        .map_err(|error| format!("Cannot sync pinned host key: {error}"))?;
    temp.persist_noclobber(known_hosts_file)
        .map_err(|error| format!("Cannot save pinned host key: {}", error.error))?;
    Ok(expected_fingerprint.to_string())
}

fn verify_private_directory(path: &Path) -> Result<(), String> {
    let metadata = fs::symlink_metadata(path)
        .map_err(|error| format!("Cannot inspect key directory: {error}"))?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err("Peer key directory must be a regular, non-symlink directory".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err("Peer key directory must be owner-only".into());
        }
    }
    Ok(())
}

fn validate_remote(address: IpAddr, user: &str, port: u16) -> Result<(), String> {
    if !is_lan_address(address) {
        return Err("Peer address must be a private, loopback, or link-local IP".into());
    }
    if matches!(address, IpAddr::V6(ip) if ip.is_unicast_link_local()) {
        return Err("Scoped IPv6 link-local peers are not supported; use a private IPv4 or IPv6 ULA address".into());
    }
    if port == 0 {
        return Err("Peer SSH port must be between 1 and 65535".into());
    }
    if user.is_empty()
        || user.len() > 128
        || user
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || c == '@' || c == '/' || c == '\\')
    {
        return Err("Invalid SSH user name".into());
    }
    Ok(())
}

fn ssh_subsystem(connection: &PeerConnection<'_>) -> Result<std::process::Child, String> {
    validate_remote(connection.address, connection.user, connection.port)?;
    if !connection.identity.is_file() || !connection.known_hosts.is_file() {
        return Err("SSH identity and known_hosts must be regular files".into());
    }
    let destination = destination(connection.user, connection.address);
    Command::new("ssh")
        .args(["-F", "/dev/null", "-T", "-p"])
        .arg(connection.port.to_string())
        .arg("-i")
        .arg(connection.identity)
        .args([
            "-oBatchMode=yes",
            "-oIdentitiesOnly=yes",
            "-oStrictHostKeyChecking=yes",
            "-oConnectTimeout=10",
            "-oServerAliveInterval=15",
            "-oServerAliveCountMax=2",
            "-oProxyCommand=none",
            "-oProxyJump=none",
            "-oCanonicalizeHostname=no",
        ])
        .arg("-o")
        .arg(format!(
            "UserKnownHostsFile={}",
            connection.known_hosts.display()
        ))
        .args(["-oForwardAgent=no", "-oClearAllForwardings=yes", "-s"])
        .arg(destination)
        .arg(TRANSFER_SUBSYSTEM)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not start OpenSSH: {e}"))
}

fn terminate_child(child: &mut std::process::Child) {
    if child.try_wait().ok().flatten().is_none() {
        let _ = child.kill();
    }
    let _ = child.wait();
}

/// Send one regular file to a trusted peer. The receiving host must have
/// explicitly enabled a share root; the server rejects existing target files.
pub fn send_file(
    connection: &PeerConnection<'_>,
    local_file: &Path,
    remote_relative_path: &Path,
) -> Result<(), String> {
    send_file_with_progress(connection, local_file, remote_relative_path, |_, _| {})
}

pub fn send_file_with_progress<F>(
    connection: &PeerConnection<'_>,
    local_file: &Path,
    remote_relative_path: &Path,
    mut progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, u64),
{
    validate_remote(connection.address, connection.user, connection.port)?;
    let metadata = fs::symlink_metadata(local_file).map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.file_type().is_symlink() {
        return Err("Only a regular, non-symlink file can be sent".into());
    }
    if metadata.len() > MAX_TRANSFER_BYTES {
        return Err(format!("Files are limited to {MAX_TRANSFER_BYTES} bytes"));
    }
    validate_relative(remote_relative_path)?;
    let mut source = fs::File::open(local_file).map_err(|e| e.to_string())?;
    let size = source.metadata().map_err(|e| e.to_string())?.len();
    if size > MAX_TRANSFER_BYTES {
        return Err(format!("Files are limited to {MAX_TRANSFER_BYTES} bytes"));
    }
    let mut child = ssh_subsystem(connection)?;
    let mut input = match child.stdin.take() {
        Some(input) => input,
        None => {
            terminate_child(&mut child);
            return Err("SSH stdin unavailable".into());
        }
    };
    let write_result = writeln!(input, "PUT {} {}", remote_relative_path.display(), size)
        .map_err(|e| e.to_string());
    if let Err(error) = write_result {
        terminate_child(&mut child);
        return Err(error);
    }
    let mut sent = 0u64;
    let mut buffer = [0; 32 * 1024];
    progress(0, size);
    while sent < size {
        let wanted = ((size - sent) as usize).min(buffer.len());
        let count = match source.read(&mut buffer[..wanted]) {
            Ok(0) => {
                terminate_child(&mut child);
                return Err("Source file changed or ended during transfer".into());
            }
            Ok(count) => count,
            Err(error) => {
                terminate_child(&mut child);
                return Err(error.to_string());
            }
        };
        if let Err(error) = input.write_all(&buffer[..count]) {
            terminate_child(&mut child);
            return Err(error.to_string());
        }
        sent += count as u64;
        progress(sent, size);
    }
    drop(input);
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "Peer rejected transfer (status {}, stderr {}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim(),
            String::from_utf8_lossy(&output.stdout).trim(),
        ));
    }
    if output.stdout != b"OK\n" {
        return Err(format!(
            "Peer rejected transfer (status {}, stdout {:?}, stderr {}): {}",
            output.status,
            output.stdout,
            String::from_utf8_lossy(&output.stderr).trim(),
            String::from_utf8_lossy(&output.stdout).trim(),
        ));
    }
    Ok(())
}

/// Receive one selected file from a trusted peer without overwriting a local file.
pub fn receive_file(
    connection: &PeerConnection<'_>,
    remote_relative_path: &Path,
    local_file: &Path,
) -> Result<(), String> {
    receive_file_with_progress(connection, remote_relative_path, local_file, |_, _| {})
}

pub fn receive_file_with_progress<F>(
    connection: &PeerConnection<'_>,
    remote_relative_path: &Path,
    local_file: &Path,
    mut progress: F,
) -> Result<(), String>
where
    F: FnMut(u64, u64),
{
    validate_remote(connection.address, connection.user, connection.port)?;
    validate_relative(remote_relative_path)?;
    let mut child = ssh_subsystem(connection)?;
    let mut input = match child.stdin.take() {
        Some(input) => input,
        None => {
            terminate_child(&mut child);
            return Err("SSH stdin unavailable".into());
        }
    };
    if let Err(error) = writeln!(input, "GET {}", remote_relative_path.display()) {
        terminate_child(&mut child);
        return Err(error.to_string());
    }
    drop(input);
    let mut output = match child.stdout.take() {
        Some(output) => output,
        None => {
            terminate_child(&mut child);
            return Err("SSH stdout unavailable".into());
        }
    };
    let mut response = Vec::new();
    let mut byte = [0; 1];
    while response.len() <= MAX_REQUEST_BYTES {
        if let Err(error) = output.read_exact(&mut byte) {
            terminate_child(&mut child);
            return Err(error.to_string());
        }
        if byte[0] == b'\n' {
            break;
        }
        response.push(byte[0]);
    }
    let header = match std::str::from_utf8(&response) {
        Ok(header) => header,
        Err(_) => {
            terminate_child(&mut child);
            return Err("Invalid transfer response".into());
        }
    };
    let Some(size) = header
        .strip_prefix("OK ")
        .and_then(|n| n.parse::<u64>().ok())
        .filter(|n| *n <= MAX_TRANSFER_BYTES)
    else {
        terminate_child(&mut child);
        return Err(format!("Peer rejected transfer: {header}"));
    };

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut destination = match options.open(local_file) {
        Ok(destination) => destination,
        Err(error) => {
            terminate_child(&mut child);
            return Err(format!("Cannot create destination file: {error}"));
        }
    };
    let mut received = 0u64;
    let mut buffer = [0; 32 * 1024];
    progress(0, size);
    let write_result = (|| {
        while received < size {
            let wanted = ((size - received) as usize).min(buffer.len());
            let count = output
                .read(&mut buffer[..wanted])
                .map_err(|error| error.to_string())?;
            if count == 0 {
                return Err("Peer closed the transfer before the file was complete".into());
            }
            destination
                .write_all(&buffer[..count])
                .map_err(|error| error.to_string())?;
            received += count as u64;
            progress(received, size);
        }
        destination.sync_all().map_err(|error| error.to_string())
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(local_file);
        terminate_child(&mut child);
        return Err(error);
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        let _ = fs::remove_file(local_file);
        return Err("SSH transfer process failed".into());
    }
    Ok(())
}

/// An owned SSH local forward bound exclusively to loopback.
pub struct ManagedTunnel {
    child: std::process::Child,
}

impl ManagedTunnel {
    pub fn is_running(&mut self) -> Result<bool, String> {
        self.child
            .try_wait()
            .map(|status| status.is_none())
            .map_err(|e| e.to_string())
    }

    pub fn stop(mut self) -> Result<(), String> {
        if self.child.try_wait().map_err(|e| e.to_string())?.is_none() {
            self.child.kill().map_err(|e| e.to_string())?;
            self.child.wait().map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

impl Drop for ManagedTunnel {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// Start one explicit private-peer TCP forward. It never binds a LAN interface
/// and it does not enable agent forwarding or any additional SSH forwards.
pub fn start_local_tunnel(
    address: IpAddr,
    ssh_port: u16,
    user: &str,
    identity: &Path,
    known_hosts: &Path,
    local_port: u16,
    peer_port: u16,
) -> Result<ManagedTunnel, String> {
    validate_remote(address, user, ssh_port)?;
    if local_port == 0 || peer_port == 0 {
        return Err("Tunnel ports must be between 1 and 65535".into());
    }
    if !identity.is_file() || !known_hosts.is_file() {
        return Err("SSH identity and known_hosts must be regular files".into());
    }
    let destination = destination(user, address);
    let child = Command::new("ssh")
        .args(["-F", "/dev/null", "-N", "-p"])
        .arg(ssh_port.to_string())
        .arg("-i")
        .arg(identity)
        .args([
            "-oBatchMode=yes",
            "-oIdentitiesOnly=yes",
            "-oStrictHostKeyChecking=yes",
            "-oConnectTimeout=10",
            "-oProxyCommand=none",
            "-oProxyJump=none",
            "-oCanonicalizeHostname=no",
        ])
        .arg("-o")
        .arg(format!("UserKnownHostsFile={}", known_hosts.display()))
        .args([
            "-oForwardAgent=no",
            "-oClearAllForwardings=yes",
            "-oExitOnForwardFailure=yes",
            "-oServerAliveInterval=30",
            "-oServerAliveCountMax=3",
            "-L",
        ])
        .arg(format!(
            "127.0.0.1:{local_port}:{}:{peer_port}",
            forward_host(address)
        ))
        .arg(destination)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not start OpenSSH tunnel: {e}"))?;
    Ok(ManagedTunnel { child })
}

fn destination(user: &str, address: IpAddr) -> String {
    match address {
        IpAddr::V4(_) => format!("{user}@{address}"),
        IpAddr::V6(_) => format!("{user}@[{address}]"),
    }
}

fn forward_host(address: IpAddr) -> String {
    match address {
        IpAddr::V4(_) => address.to_string(),
        IpAddr::V6(_) => format!("[{address}]"),
    }
}

pub(crate) fn validate_relative(path: &Path) -> Result<(), String> {
    let Some(path_text) = path.to_str() else {
        return Err("Transfer paths must be valid UTF-8".into());
    };
    if path_text.is_empty()
        || path.is_absolute()
        || path_text.len() > 1024
        || path_text
            .chars()
            .any(|c| c.is_control() || c.is_whitespace())
        || path_text
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || path
            .components()
            .any(|part| !matches!(part, std::path::Component::Normal(_)))
    {
        return Err(
            "Transfer path must be a relative path without dot, parent, or control components"
                .into(),
        );
    }
    Ok(())
}

pub(crate) fn scoped_path(root: &Path, relative: &Path, create: bool) -> Result<PathBuf, String> {
    validate_relative(relative)?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let mut parent = root.clone();
    let components: Vec<_> = relative.components().collect();
    for component in &components[..components.len() - 1] {
        let std::path::Component::Normal(name) = component else {
            return Err("Invalid transfer path".into());
        };
        parent.push(name);
        let metadata = fs::symlink_metadata(&parent).map_err(|e| e.to_string())?;
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            return Err("Transfer path may not traverse symlinks or non-directories".into());
        }
    }
    let parent = parent.canonicalize().map_err(|e| e.to_string())?;
    if !parent.starts_with(&root) {
        return Err("Transfer path escapes the configured share".into());
    }
    let std::path::Component::Normal(name) = components[components.len() - 1] else {
        return Err("Invalid transfer path".into());
    };
    let target = parent.join(name);
    match fs::symlink_metadata(&target) {
        Ok(metadata) if create => {
            let _ = metadata;
            Err("Refusing to overwrite an existing destination".into())
        }
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err("Only regular files can be transferred".into())
        }
        Ok(metadata) if metadata.len() > MAX_TRANSFER_BYTES => {
            Err(format!("Files are limited to {MAX_TRANSFER_BYTES} bytes"))
        }
        Ok(_) => Ok(target),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && create => Ok(target),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let parent =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/well-ssh-peer-tests");
            fs::create_dir_all(&parent).unwrap();
            let path = parent.join(format!(
                "{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn lan_scope_rejects_public_and_accepts_local_ranges() {
        assert!(is_lan_address("192.168.1.4".parse().unwrap()));
        assert!(is_lan_address("10.2.3.4".parse().unwrap()));
        assert!(is_lan_address("fe80::1".parse().unwrap()));
        assert!(!is_lan_address("8.8.8.8".parse().unwrap()));
        assert!(!is_lan_address("2606:4700:4700::1111".parse().unwrap()));
        assert!(is_lan_bind_address("192.168.1.4".parse().unwrap()));
        assert!(!is_lan_bind_address("127.0.0.1".parse().unwrap()));
        assert!(!is_lan_bind_address("0.0.0.0".parse().unwrap()));
        assert!(!is_lan_bind_address("8.8.8.8".parse().unwrap()));
        assert!(validate_remote("fe80::1".parse().unwrap(), "well", 22).is_err());
        assert!(validate_remote("192.168.1.1".parse().unwrap(), "well user", 22).is_err());
    }

    #[test]
    fn discovery_candidates_are_untrusted_and_strictly_parsed() {
        let candidate = parse_candidate(
            b"WELL-PEER/1 2222 Studio-1",
            "192.168.1.14".parse().unwrap(),
        )
        .unwrap();
        assert_eq!(candidate.ssh_port, 2222);
        assert_eq!(candidate.display_name, "Studio-1");
        assert!(
            parse_candidate(b"WELL-PEER/1 0 Studio-1", "192.168.1.14".parse().unwrap()).is_none()
        );
        assert!(parse_candidate(b"WELL-PEER/1 22 Studio-1", "8.8.8.8".parse().unwrap()).is_none());
        assert!(parse_candidate(
            b"WELL-PEER/1 22 name;touch",
            "192.168.1.14".parse().unwrap()
        )
        .is_none());
    }

    #[test]
    fn share_paths_are_relative_scoped_and_no_clobber() {
        let root = TestDirectory::new();
        fs::create_dir(root.path().join("drop")).unwrap();
        fs::write(root.path().join("drop/readme.txt"), b"hello").unwrap();
        assert!(scoped_path(root.path(), Path::new("drop/readme.txt"), false).is_ok());
        assert!(scoped_path(root.path(), Path::new("../secret"), false).is_err());
        assert!(scoped_path(root.path(), Path::new("drop/./readme.txt"), false).is_err());
        assert!(scoped_path(root.path(), Path::new("/etc/passwd"), false).is_err());
        assert!(scoped_path(root.path(), Path::new("drop/readme.txt"), true).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/", root.path().join("outside")).unwrap();
            assert!(scoped_path(root.path(), Path::new("outside/etc/passwd"), false).is_err());
        }
    }
}
