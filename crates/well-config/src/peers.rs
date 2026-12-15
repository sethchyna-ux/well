//! Versioned, owner-only settings for explicitly trusted LAN peers.
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    net::IpAddr,
    path::{Path, PathBuf},
};

const REGISTRY_VERSION: u32 = 1;
const MAX_REGISTRY_BYTES: u64 = 256 * 1024;
const MAX_PEERS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrustedPeer {
    pub id: String,
    pub name: String,
    pub address: String,
    pub ssh_port: u16,
    pub ssh_user: String,
    pub identity_file: String,
    pub known_hosts_file: String,
    pub host_fingerprint: String,
}

impl TrustedPeer {
    pub fn validate(&self) -> Result<(), String> {
        let address: IpAddr = self
            .address
            .parse()
            .map_err(|_| "Trusted peer address must be a literal LAN IP".to_string())?;
        let is_lan = match address {
            IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
            IpAddr::V6(ip) => {
                ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
            }
        };
        if !is_lan || matches!(address, IpAddr::V6(ip) if ip.is_unicast_link_local()) {
            return Err("Trusted peer address must be a supported LAN IP".into());
        }
        if self.id.is_empty()
            || self.id.len() > 96
            || !self
                .id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            || self.name.trim().is_empty()
            || self.name.len() > 64
            || self.name.chars().any(char::is_control)
        {
            return Err("Trusted peer id or name is invalid".into());
        }
        if self.ssh_port == 0
            || self.ssh_user.is_empty()
            || self.ssh_user.len() > 128
            || self
                .ssh_user
                .chars()
                .any(|c| c.is_whitespace() || c.is_control() || matches!(c, '@' | '/' | '\\'))
        {
            return Err("Trusted peer SSH user or port is invalid".into());
        }
        if !Path::new(&self.identity_file).is_absolute()
            || self.identity_file.len() > 4096
            || self.identity_file.chars().any(char::is_control)
            || !Path::new(&self.known_hosts_file).is_absolute()
            || self.known_hosts_file.len() > 4096
            || self.known_hosts_file.chars().any(char::is_control)
            || !self.host_fingerprint.starts_with("SHA256:")
            || self.host_fingerprint.len() != 50
            || self.host_fingerprint[7..].len() != 43
            || !self.host_fingerprint[7..]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/'))
        {
            return Err("Trusted peer identity, host-key file, or fingerprint is invalid".into());
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerRegistry {
    pub version: u32,
    pub peers: Vec<TrustedPeer>,
}

impl Default for PeerRegistry {
    fn default() -> Self {
        Self {
            version: REGISTRY_VERSION,
            peers: Vec::new(),
        }
    }
}

impl PeerRegistry {
    pub fn validate(&self) -> Result<(), String> {
        if self.version != REGISTRY_VERSION {
            return Err(format!(
                "Unsupported trusted-peer settings version {}",
                self.version
            ));
        }
        if self.peers.len() > MAX_PEERS {
            return Err(format!("At most {MAX_PEERS} trusted peers may be stored"));
        }
        let mut ids = std::collections::HashSet::new();
        for peer in &self.peers {
            peer.validate()?;
            if !ids.insert(&peer.id) {
                return Err("Trusted peer ids must be unique".into());
            }
        }
        Ok(())
    }
}

/// Atomic, owner-only persistence for the separate peer registry.
pub struct PeerRegistryStore {
    path: PathBuf,
    original: Option<Vec<u8>>,
}

impl PeerRegistryStore {
    pub fn default_path() -> io::Result<PathBuf> {
        let configured = super::ConfigStore::default_path()?.with_file_name("trusted-peers.toml");
        if configured.is_absolute() {
            Ok(configured)
        } else {
            Ok(std::env::current_dir()?.join(configured))
        }
    }

    pub fn load_default() -> io::Result<(Self, PeerRegistry)> {
        Self::load(Self::default_path()?)
    }

    pub fn load(path: PathBuf) -> io::Result<(Self, PeerRegistry)> {
        let original = read_registry_file(&path)?;
        let registry = match &original {
            Some(bytes) => {
                let text = std::str::from_utf8(bytes)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                toml::from_str::<PeerRegistry>(text)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            }
            None => PeerRegistry::default(),
        };
        registry
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok((Self { path, original }, registry))
    }

    pub fn save(&mut self, registry: &PeerRegistry) -> io::Result<()> {
        registry
            .validate()
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let bytes = toml::to_string_pretty(registry)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            .into_bytes();
        if bytes.len() as u64 > MAX_REGISTRY_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Trusted-peer settings exceed the size limit",
            ));
        }
        let parent = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(parent)?;
        ensure_private_directory(parent)?;

        let lock_path = self.path.with_extension("toml.lock");
        if let Ok(metadata) = fs::symlink_metadata(&lock_path) {
            if !metadata.is_file() || metadata.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Trusted-peer settings lock must be a regular file",
                ));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if metadata.permissions().mode() & 0o077 != 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "Trusted-peer settings lock must be owner-only",
                    ));
                }
            }
        }
        let mut lock_options = OpenOptions::new();
        lock_options
            .create(true)
            .read(true)
            .write(true)
            .truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            lock_options.mode(0o600);
        }
        let lock = lock_options.open(lock_path)?;
        lock.try_lock().map_err(|_| {
            io::Error::other("Another Well instance is updating trusted-peer settings")
        })?;

        if read_registry_file(&self.path)? != self.original {
            return Err(io::Error::other(
                "Trusted-peer settings changed on disk; reload before saving",
            ));
        }
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(&bytes)?;
        temp.as_file().sync_all()?;
        temp.persist(&self.path).map_err(|e| e.error)?;
        self.original = Some(bytes);
        let _ = fs::File::open(parent).and_then(|f| f.sync_all());
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn read_registry_file(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Trusted-peer settings must be a regular, non-symlink file",
        ));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    ensure_private_directory(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Trusted-peer settings must be owner-only",
            ));
        }
    }
    if metadata.len() > MAX_REGISTRY_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Trusted-peer settings exceed the size limit",
        ));
    }
    let file = fs::File::open(path)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    file.take(MAX_REGISTRY_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_REGISTRY_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Trusted-peer settings exceed the size limit",
        ));
    }
    Ok(Some(bytes))
}

fn ensure_private_directory(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Trusted-peer settings directory must be a regular directory",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Trusted-peer settings directory must be owner-only",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            static NEXT_ID: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let parent =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/well-config-peer-tests");
            fs::create_dir_all(&parent).unwrap();
            let path = parent.join(format!(
                "{}-{}",
                std::process::id(),
                NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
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

    fn peer() -> TrustedPeer {
        TrustedPeer {
            id: "peer-1".into(),
            name: "Studio".into(),
            address: "192.168.1.20".into(),
            ssh_port: 2222,
            ssh_user: "well".into(),
            identity_file: "/home/well/.ssh/id_ed25519".into(),
            known_hosts_file: "/home/well/.config/well/peer-host-keys/peer-1".into(),
            host_fingerprint: "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
        }
    }

    #[test]
    fn registry_is_versioned_validated_and_round_trips() {
        let dir = TestDirectory::new();
        let path = dir.path().join("settings").join("trusted-peers.toml");
        let (mut store, loaded) = PeerRegistryStore::load(path.clone()).unwrap();
        assert_eq!(loaded.version, REGISTRY_VERSION);
        let registry = PeerRegistry {
            version: REGISTRY_VERSION,
            peers: vec![peer()],
        };
        store.save(&registry).unwrap();
        assert_eq!(PeerRegistryStore::load(path).unwrap().1, registry);
    }

    #[test]
    fn registry_rejects_public_peers_unknown_versions_and_duplicate_ids() {
        let mut public = peer();
        public.address = "8.8.8.8".into();
        assert!(public.validate().is_err());
        let mut malformed_user = peer();
        malformed_user.ssh_user = "well user".into();
        assert!(malformed_user.validate().is_err());
        let unsupported = PeerRegistry {
            version: REGISTRY_VERSION + 1,
            ..PeerRegistry::default()
        };
        assert!(unsupported.validate().is_err());
        let duplicates = PeerRegistry {
            peers: vec![peer(), peer()],
            ..PeerRegistry::default()
        };
        assert!(duplicates.validate().is_err());
    }

    #[test]
    fn registry_load_rejects_future_version_without_rewriting() {
        let dir = TestDirectory::new();
        let path = dir.path().join("settings").join("trusted-peers.toml");
        let (mut store, _) = PeerRegistryStore::load(path.clone()).unwrap();
        store.save(&PeerRegistry::default()).unwrap();
        let original = b"version = 2\npeers = []\n";
        fs::write(&path, original).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert!(PeerRegistryStore::load(path.clone()).is_err());
        assert_eq!(fs::read(path).unwrap(), original);
    }

    #[cfg(unix)]
    #[test]
    fn registry_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TestDirectory::new();
        let path = dir.path().join("settings").join("trusted-peers.toml");
        let (mut store, _) = PeerRegistryStore::load(path.clone()).unwrap();
        store.save(&PeerRegistry::default()).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
