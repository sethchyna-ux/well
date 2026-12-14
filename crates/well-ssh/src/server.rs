//! Authenticated SSH terminal hosting, isolated from the system SSH daemon.
use portable_pty::{CommandBuilder, MasterPty, PtySize};
use russh::{
    server::{self, Handler, Server, Session},
    Channel, ChannelId, Pty,
};
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::SocketAddr,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
};
use tokio::sync::oneshot;

type Error = Box<dyn std::error::Error + Send + Sync>;
#[derive(Clone, Debug)]
pub struct HostConfig {
    pub address: SocketAddr,
    pub public_key_auth: bool,
    pub password_auth: bool,
    pub home: PathBuf,
    pub user: String,
    /// Optional, explicitly configured root for the authenticated file-transfer subsystem.
    pub file_share_root: Option<PathBuf>,
    /// UDP discovery responder is started only when explicitly enabled.
    pub lan_discovery: bool,
}
#[derive(Debug)]
pub struct SshHost {
    stop: Mutex<Option<oneshot::Sender<()>>>,
    pub running: AtomicBool,
    pub message: Mutex<String>,
}
impl SshHost {
    pub fn start(config: HostConfig) -> Arc<Self> {
        let (stop_tx, stop_rx) = oneshot::channel();
        let state = Arc::new(Self {
            stop: Mutex::new(Some(stop_tx)),
            running: AtomicBool::new(false),
            message: Mutex::new("Starting SSH host…".into()),
        });
        let weak = Arc::downgrade(&state);
        std::thread::spawn(move || {
            let result = (|| -> Result<(), Error> {
                let runtime = tokio::runtime::Runtime::new()?;
                let weak = weak.clone();
                runtime.block_on(async move {
                    let user = config.user;
                    let home = config.home;
                    let authorized = if config.public_key_auth {
                        std::fs::read_to_string(home.join(".ssh/authorized_keys"))?
                            .lines()
                            .filter_map(|line| russh::keys::PublicKey::from_openssh(line).ok())
                            .collect()
                    } else {
                        Vec::new()
                    };
                    let password = if config.password_auth {
                        Some(std::env::var("WELL_SSH_PASSWORD").map_err(|_| {
                            "Password auth requires WELL_SSH_PASSWORD in the launching environment"
                        })?)
                    } else {
                        None
                    };
                    if authorized.is_empty() && password.is_none() {
                        return Err("No authorized keys or password configured".into());
                    }
                    let dir = home.join(".local/state/well/ssh-host");
                    std::fs::create_dir_all(&dir)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
                    }
                    let key_path = dir.join("host_ed25519");
                    if !key_path.exists() {
                        let status = std::process::Command::new("ssh-keygen")
                            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                            .arg(&key_path)
                            .stdin(std::process::Stdio::null())
                            .status()?;
                        if !status.success() {
                            return Err("Host key generation failed".into());
                        }
                    }
                    let key = russh::keys::load_secret_key(&key_path, None)?;
                    let fingerprint = key
                        .public_key()
                        .fingerprint(russh::keys::HashAlg::Sha256)
                        .to_string();
                    let conf = Arc::new(server::Config {
                        keys: vec![key],
                        auth_rejection_time: std::time::Duration::from_secs(1),
                        inactivity_timeout: Some(std::time::Duration::from_secs(3600)),
                        ..Default::default()
                    });
                    let file_share_root = config
                        .file_share_root
                        .as_deref()
                        .map(std::fs::canonicalize)
                        .transpose()?;
                    if file_share_root.as_ref().is_some_and(|path| !path.is_dir()) {
                        return Err("File share root must be an existing directory".into());
                    }
                    if file_share_root.is_some() {
                        validate_file_share_bind_address(config.address.ip())?;
                    }
                    let transfer_only = file_share_root.is_some();
                    let listener = tokio::net::TcpListener::bind(config.address).await?;
                    let _discovery = if config.lan_discovery {
                        let address = listener.local_addr()?.ip();
                        if !crate::peer::is_lan_bind_address(address) {
                            return Err(
                                "LAN discovery requires binding SSH to a private/link-local IPv4 address"
                                    .into(),
                            );
                        }
                        let name =
                            std::env::var("WELL_PEER_NAME").unwrap_or_else(|_| "Well".into());
                        Some(crate::peer::PeerDiscoveryService::start(
                            listener.local_addr()?.port(),
                            &name,
                        )?)
                    } else {
                        None
                    };
                    let password = password.map(|p| Password::new(&p));
                    let mut factory = Factory {
                        auth: Arc::new(Auth {
                            user,
                            authorized,
                            password,
                            home,
                            file_share_root,
                        }),
                    };
                    if let Some(state) = weak.upgrade() {
                        state.running.store(true, Ordering::Release);
                        *state.message.lock().unwrap() = format!(
                            "SSH listening on {} · {fingerprint}{}{}",
                            listener.local_addr()?,
                            if transfer_only { " · transfer-only" } else { "" },
                            if config.lan_discovery {
                                " · LAN discovery enabled"
                            } else {
                                ""
                            },
                        );
                    }
                    let running = factory.run_on_socket(conf, &listener);
                    tokio::select! {result=running=>{result?;},_=stop_rx=>{}}
                    Ok(())
                })
            })();
            if let Some(state) = weak.upgrade() {
                state.running.store(false, Ordering::Release);
                *state.message.lock().unwrap() = match result {
                    Ok(()) => "SSH host stopped".into(),
                    Err(e) => format!("SSH host failed: {e}"),
                };
            }
        });
        state
    }
    pub fn stop(&self) {
        if let Some(tx) = self.stop.lock().unwrap().take() {
            let _ = tx.send(());
        }
    }
}
impl Drop for SshHost {
    fn drop(&mut self) {
        self.stop();
    }
}
struct Password {
    salt: [u8; 16],
    hash: [u8; 32],
}
impl Password {
    fn new(value: &str) -> Self {
        use ring::{
            pbkdf2,
            rand::{SecureRandom, SystemRandom},
        };
        let mut p = Self {
            salt: [0; 16],
            hash: [0; 32],
        };
        SystemRandom::new()
            .fill(&mut p.salt)
            .expect("OS randomness");
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA256,
            std::num::NonZeroU32::new(100_000).unwrap(),
            &p.salt,
            value.as_bytes(),
            &mut p.hash,
        );
        p
    }
    fn matches(&self, value: &str) -> bool {
        ring::pbkdf2::verify(
            ring::pbkdf2::PBKDF2_HMAC_SHA256,
            std::num::NonZeroU32::new(100_000).unwrap(),
            &self.salt,
            value.as_bytes(),
            &self.hash,
        )
        .is_ok()
    }
}
struct Auth {
    user: String,
    authorized: Vec<russh::keys::PublicKey>,
    password: Option<Password>,
    home: PathBuf,
    file_share_root: Option<PathBuf>,
}
struct Factory {
    auth: Arc<Auth>,
}
impl Server for Factory {
    type Handler = TerminalHandler;
    fn new_client(&mut self, _: Option<SocketAddr>) -> Self::Handler {
        TerminalHandler {
            auth: self.auth.clone(),
            channels: HashMap::new(),
            size: PtySize::default(),
            transfer_channels: HashMap::new(),
        }
    }
}
struct Terminal {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Box<dyn portable_pty::ChildKiller + Send + Sync>,
}
impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = self.killer.kill();
    }
}
struct TerminalHandler {
    auth: Arc<Auth>,
    channels: HashMap<ChannelId, Terminal>,
    size: PtySize,
    transfer_channels: HashMap<ChannelId, TransferState>,
}
#[derive(Default)]
struct TransferState {
    buffer: Vec<u8>,
    upload: Option<(PathBuf, usize)>,
}
impl TerminalHandler {
    fn start_shell(
        &mut self,
        id: ChannelId,
        command: Option<&[u8]>,
        session: &mut Session,
    ) -> Result<(), Error> {
        if self.auth.file_share_root.is_some() {
            session.channel_failure(id)?;
            return Ok(());
        }
        if self.channels.contains_key(&id) {
            session.channel_failure(id)?;
            return Ok(());
        }
        let pair = portable_pty::native_pty_system().openpty(self.size)?;
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let mut cmd = CommandBuilder::new(shell);
        if let Some(command) = command {
            cmd.arg("-c");
            cmd.arg(std::str::from_utf8(command)?);
        } else {
            cmd.arg("-l");
        }
        cmd.cwd(&self.auth.home);
        cmd.env("TERM", "xterm-256color");
        cmd.env("HOME", &self.auth.home);
        cmd.env_remove("WELL_SSH_PASSWORD");
        let mut child = pair.slave.spawn_command(cmd)?;
        let killer = child.clone_killer();
        drop(pair.slave);
        let mut reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let handle = session.handle();
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<Vec<u8>>>(16);
        let (exit_tx, exit_rx) = oneshot::channel();
        std::thread::spawn(move || {
            let mut data = [0; 8192];
            loop {
                match reader.read(&mut data) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.blocking_send(Some(data[..n].to_vec())).is_err() {
                            break;
                        }
                    }
                }
            }
            let _ = exit_tx.send(child.wait().map(|s| s.exit_code()).unwrap_or(1));
        });
        tokio::spawn(async move {
            while let Some(data) = rx.recv().await {
                if let Some(data) = data {
                    if handle.data(id, data).await.is_err() {
                        break;
                    }
                }
            }
            let code = exit_rx.await.unwrap_or(1);
            let _ = handle.exit_status_request(id, code).await;
            let _ = handle.eof(id).await;
            let _ = handle.close(id).await;
        });
        self.channels.insert(
            id,
            Terminal {
                master: pair.master,
                writer,
                killer,
            },
        );
        session.channel_success(id)?;
        Ok(())
    }
}
impl Handler for TerminalHandler {
    type Error = Error;
    async fn auth_publickey(
        &mut self,
        user: &str,
        key: server::VerifiedPublicKey<'_>,
    ) -> Result<server::Auth, Error> {
        Ok(
            if user == self.auth.user
                && self
                    .auth
                    .authorized
                    .iter()
                    .any(|allowed| allowed.key_data() == key.public_key.key_data())
            {
                server::Auth::Accept
            } else {
                server::Auth::reject()
            },
        )
    }
    async fn auth_password(&mut self, user: &str, password: &str) -> Result<server::Auth, Error> {
        Ok(
            if user == self.auth.user
                && self
                    .auth
                    .password
                    .as_ref()
                    .is_some_and(|p| p.matches(password))
            {
                server::Auth::Accept
            } else {
                server::Auth::reject()
            },
        )
    }
    async fn channel_open_session(
        &mut self,
        _: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), Error> {
        reply.accept().await;
        Ok(())
    }
    async fn pty_request(
        &mut self,
        id: ChannelId,
        _: &str,
        cols: u32,
        rows: u32,
        _: u32,
        _: u32,
        _: &[(Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Error> {
        self.size = PtySize {
            rows: rows.clamp(1, 1000) as u16,
            cols: cols.clamp(1, 1000) as u16,
            pixel_width: 0,
            pixel_height: 0,
        };
        session.channel_success(id)?;
        Ok(())
    }
    async fn shell_request(&mut self, id: ChannelId, session: &mut Session) -> Result<(), Error> {
        self.start_shell(id, None, session)
    }
    async fn exec_request(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Error> {
        self.start_shell(id, Some(data), session)
    }
    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Error> {
        if name != crate::peer::TRANSFER_SUBSYSTEM
            || self.auth.file_share_root.is_none()
            || self.transfer_channels.len() >= 2
        {
            session.channel_failure(id)?;
            return Ok(());
        }
        self.transfer_channels.insert(id, TransferState::default());
        session.channel_success(id)?;
        Ok(())
    }
    async fn window_change_request(
        &mut self,
        id: ChannelId,
        cols: u32,
        rows: u32,
        _: u32,
        _: u32,
        _: &mut Session,
    ) -> Result<(), Error> {
        if let Some(pty) = self.channels.get(&id) {
            pty.master.resize(PtySize {
                rows: rows.clamp(1, 1000) as u16,
                cols: cols.clamp(1, 1000) as u16,
                pixel_width: 0,
                pixel_height: 0,
            })?;
        }
        Ok(())
    }
    async fn data(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Error> {
        if self.transfer_channels.contains_key(&id) {
            return self.handle_transfer_data(id, data, session);
        }
        if let Some(pty) = self.channels.get_mut(&id) {
            pty.writer.write_all(data)?;
            pty.writer.flush()?;
        }
        Ok(())
    }
    async fn channel_close(&mut self, id: ChannelId, _: &mut Session) -> Result<(), Error> {
        self.channels.remove(&id);
        self.transfer_channels.remove(&id);
        Ok(())
    }
}

impl TerminalHandler {
    fn handle_transfer_data(
        &mut self,
        id: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Error> {
        use crate::peer::{scoped_path, MAX_TRANSFER_BYTES};

        let Some(mut state) = self.transfer_channels.remove(&id) else {
            return Ok(());
        };
        let maximum = MAX_TRANSFER_BYTES as usize + 4096;
        if state.buffer.len().saturating_add(data.len()) > maximum {
            session.data(id, "ERR request exceeds transfer limit\n")?;
            session.exit_status_request(id, 1)?;
            session.eof(id)?;
            session.close(id)?;
            return Ok(());
        }
        state.buffer.extend_from_slice(data);
        let root = self
            .auth
            .file_share_root
            .as_deref()
            .expect("transfer subsystem only enabled with a configured root");

        if let Some((path, expected)) = state.upload.take() {
            if state.buffer.len() < expected {
                state.upload = Some((path, expected));
                self.transfer_channels.insert(id, state);
                return Ok(());
            }
            if state.buffer.len() != expected {
                session.data(id, "ERR upload length mismatch\n")?;
                session.exit_status_request(id, 1)?;
                session.eof(id)?;
                session.close(id)?;
                return Ok(());
            }
            let result = (|| -> Result<(), String> {
                let target = scoped_path(root, &path, true)?;
                let parent = target.parent().ok_or("Share target has no parent")?;
                let mut temporary =
                    tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
                temporary
                    .write_all(&state.buffer)
                    .map_err(|e| e.to_string())?;
                temporary.as_file().sync_all().map_err(|e| e.to_string())?;
                temporary
                    .persist_noclobber(&target)
                    .map_err(|error| error.error.to_string())?;
                Ok(())
            })();
            match result {
                Ok(()) => {
                    session.data(id, "OK\n")?;
                    session.exit_status_request(id, 0)?;
                }
                Err(error) => {
                    session.data(id, format!("ERR {error}\n"))?;
                    session.exit_status_request(id, 1)?;
                }
            }
            session.eof(id)?;
            session.close(id)?;
            return Ok(());
        }

        let Some(newline) = state.buffer.iter().position(|byte| *byte == b'\n') else {
            if state.buffer.len() > 4096 {
                session.data(id, "ERR request header too long\n")?;
                session.exit_status_request(id, 1)?;
                session.eof(id)?;
                session.close(id)?;
            } else {
                self.transfer_channels.insert(id, state);
            }
            return Ok(());
        };
        if newline > 4096 {
            session.data(id, "ERR request header too long\n")?;
            session.exit_status_request(id, 1)?;
            session.eof(id)?;
            session.close(id)?;
            return Ok(());
        }
        let header = std::str::from_utf8(&state.buffer[..newline])?.to_owned();
        let payload = state.buffer.split_off(newline + 1);
        let fields: Vec<_> = header.split_whitespace().collect();
        match fields.as_slice() {
            ["GET", relative] if payload.is_empty() => {
                let path = std::path::Path::new(relative);
                let result = (|| -> Result<Vec<u8>, String> {
                    let target = scoped_path(root, path, false)?;
                    let file = std::fs::File::open(&target).map_err(|e| e.to_string())?;
                    let metadata = file.metadata().map_err(|e| e.to_string())?;
                    if metadata.len() > MAX_TRANSFER_BYTES {
                        return Err(format!("Files are limited to {MAX_TRANSFER_BYTES} bytes"));
                    }
                    let mut bytes = Vec::with_capacity(metadata.len() as usize);
                    file.take(MAX_TRANSFER_BYTES + 1)
                        .read_to_end(&mut bytes)
                        .map_err(|e| e.to_string())?;
                    if bytes.len() as u64 > MAX_TRANSFER_BYTES {
                        return Err(format!("Files are limited to {MAX_TRANSFER_BYTES} bytes"));
                    }
                    Ok(bytes)
                })();
                match result {
                    Ok(bytes) => {
                        session.data(id, format!("OK {}\n", bytes.len()))?;
                        session.data(id, bytes)?;
                        session.exit_status_request(id, 0)?;
                    }
                    Err(error) => {
                        session.data(id, format!("ERR {error}\n"))?;
                        session.exit_status_request(id, 1)?;
                    }
                }
                session.eof(id)?;
                session.close(id)?;
            }
            ["PUT", relative, size] => {
                let path = std::path::Path::new(relative);
                let size = size
                    .parse::<u64>()
                    .ok()
                    .filter(|value| *value <= MAX_TRANSFER_BYTES);
                let Some(size) = size else {
                    session.data(id, "ERR invalid upload size\n")?;
                    session.exit_status_request(id, 1)?;
                    session.eof(id)?;
                    session.close(id)?;
                    return Ok(());
                };
                let upload_path = path.to_path_buf();
                if let Err(error) = scoped_path(root, &upload_path, true) {
                    session.data(id, format!("ERR {error}\n"))?;
                    session.exit_status_request(id, 1)?;
                    session.eof(id)?;
                    session.close(id)?;
                    return Ok(());
                }
                let size = size as usize;
                if payload.len() > size {
                    session.data(id, "ERR upload length mismatch\n")?;
                    session.exit_status_request(id, 1)?;
                    session.eof(id)?;
                    session.close(id)?;
                } else if payload.len() == size {
                    state.buffer = payload;
                    state.upload = Some((upload_path, size));
                    self.transfer_channels.insert(id, state);
                    return self.handle_transfer_data(id, &[], session);
                } else {
                    state.buffer = payload;
                    state.upload = Some((upload_path, size));
                    self.transfer_channels.insert(id, state);
                }
            }
            _ => {
                session.data(id, "ERR malformed or unsupported request\n")?;
                session.exit_status_request(id, 1)?;
                session.eof(id)?;
                session.close(id)?;
            }
        }
        Ok(())
    }
}

fn validate_file_share_bind_address(address: std::net::IpAddr) -> Result<(), &'static str> {
    if crate::peer::is_lan_address(address)
        && !matches!(address, std::net::IpAddr::V6(ip) if ip.is_unicast_link_local())
    {
        Ok(())
    } else {
        Err("File sharing is LAN-only; bind SSH to a private or loopback address")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_sharing_bind_scope_rejects_public_addresses() {
        assert!(validate_file_share_bind_address("8.8.8.8".parse().unwrap()).is_err());
        assert!(validate_file_share_bind_address("192.168.1.20".parse().unwrap()).is_ok());
        assert!(validate_file_share_bind_address("127.0.0.1".parse().unwrap()).is_ok());
        assert!(validate_file_share_bind_address("fe80::1".parse().unwrap()).is_err());
    }

    struct TestDirectory(std::path::PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let parent = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/well-ssh-server-tests");
            std::fs::create_dir_all(&parent).unwrap();
            let path = parent.join(format!(
                "{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn real_openssh_authentication_exec_and_shutdown() {
        let root = TestDirectory::new();
        let home = root.path().to_path_buf();
        std::fs::create_dir(home.join(".ssh")).unwrap();
        let key = home.join("identity");
        assert!(std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()
            .unwrap()
            .success());
        std::fs::copy(home.join("identity.pub"), home.join(".ssh/authorized_keys")).unwrap();
        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = probe.local_addr().unwrap();
        drop(probe);
        let host = SshHost::start(HostConfig {
            address,
            public_key_auth: true,
            password_auth: false,
            home: home.clone(),
            user: "well-test".into(),
            file_share_root: None,
            lan_discovery: false,
        });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !host.running.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < until,
                "{}",
                host.message.lock().unwrap()
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let result = std::process::Command::new("ssh")
            .args([
                "-T",
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=accept-new",
                "-oIdentitiesOnly=yes",
                "-oConnectTimeout=5",
                "-o",
            ])
            .arg(format!(
                "UserKnownHostsFile={}",
                home.join("known_hosts").display()
            ))
            .arg("-i")
            .arg(key)
            .arg("-p")
            .arg(address.port().to_string())
            .arg("well-test@127.0.0.1")
            .arg("printf WELL_SSH_EXEC_VERIFIED")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("WELL_SSH_EXEC_VERIFIED"));
        let denied = std::process::Command::new("ssh")
            .args([
                "-T",
                "-oBatchMode=yes",
                "-oStrictHostKeyChecking=yes",
                "-oIdentitiesOnly=yes",
                "-oIdentityFile=none",
                "-o",
            ])
            .arg(format!(
                "UserKnownHostsFile={}",
                home.join("known_hosts").display()
            ))
            .arg("-p")
            .arg(address.port().to_string())
            .arg("wrong-user@127.0.0.1")
            .arg("true")
            .output()
            .unwrap();
        assert!(!denied.status.success());
        host.stop();
        let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while host.running.load(Ordering::Acquire) {
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn pinned_ssh_file_transfer_is_limited_to_opted_in_share_root() {
        let root = TestDirectory::new();
        let home = root.path().join("home");
        let share = root.path().join("share");
        let downloads = root.path().join("downloads");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::create_dir(&share).unwrap();
        std::fs::create_dir(share.join("uploads")).unwrap();
        std::fs::create_dir(&downloads).unwrap();
        let key = root.path().join("identity");
        assert!(std::process::Command::new("ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-f"])
            .arg(&key)
            .status()
            .unwrap()
            .success());
        std::fs::copy(key.with_extension("pub"), home.join(".ssh/authorized_keys")).unwrap();

        let probe = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = probe.local_addr().unwrap();
        drop(probe);
        let host = SshHost::start(HostConfig {
            address,
            public_key_auth: true,
            password_auth: false,
            home,
            user: "well-test".into(),
            file_share_root: Some(share.clone()),
            lan_discovery: false,
        });
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !host.running.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < until,
                "{}",
                host.message.lock().unwrap()
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }

        let host_public_key = std::fs::read_to_string(
            root.path()
                .join("home/.local/state/well/ssh-host/host_ed25519.pub"),
        )
        .unwrap();
        let host_key_file = root
            .path()
            .join("home/.local/state/well/ssh-host/host_ed25519");
        let host_fingerprint = std::process::Command::new("ssh-keygen")
            .args(["-lf"])
            .arg(format!("{}.pub", host_key_file.display()))
            .args(["-E", "sha256"])
            .output()
            .unwrap();
        assert!(host_fingerprint.status.success());
        let fingerprint = String::from_utf8_lossy(&host_fingerprint.stdout)
            .split_whitespace()
            .nth(1)
            .unwrap()
            .to_string();
        let known_hosts = root
            .path()
            .join("peer-host-keys")
            .join("pinned-known-hosts");
        let wrong_fingerprint = format!("SHA256:{}", "B".repeat(43));
        assert!(crate::peer::pin_peer_host_key(
            "127.0.0.1".parse().unwrap(),
            address.port(),
            &wrong_fingerprint,
            &known_hosts,
        )
        .is_err());
        crate::peer::pin_peer_host_key(
            "127.0.0.1".parse().unwrap(),
            address.port(),
            &fingerprint,
            &known_hosts,
        )
        .unwrap();
        crate::peer::verify_pinned_host_key_file(
            "127.0.0.1".parse().unwrap(),
            address.port(),
            &fingerprint,
            &known_hosts,
        )
        .unwrap();
        assert!(crate::peer::verify_pinned_host_key_file(
            "127.0.0.1".parse().unwrap(),
            address.port(),
            &wrong_fingerprint,
            &known_hosts,
        )
        .is_err());
        let pinned = std::fs::read_to_string(&known_hosts).unwrap();
        assert!(pinned.contains(host_public_key.split_whitespace().next().unwrap()));
        let denied_shell = std::process::Command::new("ssh")
            .args(["-T", "-p"])
            .arg(address.port().to_string())
            .arg("-i")
            .arg(&key)
            .args([
                "-oBatchMode=yes",
                "-oIdentitiesOnly=yes",
                "-oStrictHostKeyChecking=yes",
            ])
            .arg("-o")
            .arg(format!("UserKnownHostsFile={}", known_hosts.display()))
            .arg("well-test@127.0.0.1")
            .arg("true")
            .output()
            .unwrap();
        assert!(
            !denied_shell.status.success(),
            "a file-sharing-only SSH host must reject shell commands"
        );
        let source = root.path().join("source.txt");
        std::fs::write(&source, b"private LAN payload").unwrap();
        let destination = downloads.join("received.txt");
        let peer = "127.0.0.1".parse().unwrap();
        let connection = crate::peer::PeerConnection {
            address: peer,
            port: address.port(),
            user: "well-test",
            identity: &key,
            known_hosts: &known_hosts,
        };
        let mut upload_progress = Vec::new();
        crate::peer::send_file_with_progress(
            &connection,
            &source,
            std::path::Path::new("uploads/source.txt"),
            |sent, total| upload_progress.push((sent, total)),
        )
        .unwrap();
        assert_eq!(upload_progress.last(), Some(&(19, 19)));
        assert_eq!(
            std::fs::read(share.join("uploads/source.txt")).unwrap(),
            b"private LAN payload"
        );
        let mut download_progress = Vec::new();
        crate::peer::receive_file_with_progress(
            &connection,
            std::path::Path::new("uploads/source.txt"),
            &destination,
            |received, total| download_progress.push((received, total)),
        )
        .unwrap();
        assert_eq!(download_progress.last(), Some(&(19, 19)));
        assert_eq!(std::fs::read(&destination).unwrap(), b"private LAN payload");
        let protected = downloads.join("already-exists.txt");
        std::fs::write(&protected, b"keep local data").unwrap();
        assert!(crate::peer::receive_file(
            &connection,
            std::path::Path::new("uploads/source.txt"),
            &protected,
        )
        .is_err());
        assert_eq!(std::fs::read(&protected).unwrap(), b"keep local data");
        assert!(crate::peer::send_file(
            &connection,
            &source,
            std::path::Path::new("uploads/source.txt"),
        )
        .is_err());
        host.stop();
    }
}
