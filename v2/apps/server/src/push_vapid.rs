//! VAPID key and authorization for Web Push (app lane A3). One P-256 key per
//! installation, created on first use and kept owner-only on disk under the
//! server home (never in the database, a response or a log). Only the public
//! key is shared with browsers. Pushes carry no payload, so this is the only
//! Web Push secret.
use ring::{
    rand::SystemRandom,
    signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING},
};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

/// The key file under the server home (PKCS#8, mode 0600).
pub const KEY_FILE: &str = "push-vapid.pk8";

/// Base64url without padding (RFC 7515 / RFC 8292).
pub fn b64url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        let take = chunk.len() + 1;
        for index in 0..take {
            out.push(char::from(
                ALPHABET[((n >> (18 - 6 * index)) & 63) as usize],
            ));
        }
    }
    out
}

/// A PKCS#8 P-256 document is about 138 bytes.
const MAX_KEY_BYTES: u64 = 512;
/// How long a reader waits for a creator on a filesystem without
/// `RENAME_NOREPLACE` to drop its temporary second link (see `publish`).
const LINK_SETTLE_TRIES: u32 = 50;
const LINK_SETTLE_STEP: std::time::Duration = std::time::Duration::from_millis(10);

enum Custody {
    Key(Vec<u8>),
    /// A regular private file of this user that has a second link.
    ExtraLink,
}

fn path_exists(path: &Path) -> Result<bool, &'static str> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err("push key cannot be read"),
    }
}

/// Open without following a link and without blocking (a FIFO in its place
/// must not hang the server), then check the opened file itself.
fn read_private(path: &Path) -> Result<Custody, &'static str> {
    use rustix::fs::{fstat, open, FileType, Mode, OFlags};
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| "push key cannot be read")?;
    let meta = fstat(&fd).map_err(|_| "push key cannot be read")?;
    if FileType::from_raw_mode(meta.st_mode) != FileType::RegularFile
        || meta.st_mode & 0o077 != 0
        || meta.st_uid != rustix::process::geteuid().as_raw()
    {
        return Err("push key must be a private file of this user");
    }
    if meta.st_nlink != 1 {
        return Ok(Custody::ExtraLink);
    }
    let mut bytes = Vec::new();
    fs::File::from(fd)
        .take(MAX_KEY_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "push key cannot be read")?;
    if bytes.len() as u64 > MAX_KEY_BYTES {
        return Err("push key is invalid");
    }
    Ok(Custody::Key(bytes))
}

/// Publish a complete temporary key file under `path` unless a key is
/// already there. `RENAME_NOREPLACE` does this in one step, so the key never
/// has a second link. On a filesystem without it, the key is linked and the
/// temporary name removed at once; readers wait out that short second link.
fn publish(temporary: &Path, path: &Path) -> std::io::Result<()> {
    use rustix::{
        fs::{renameat_with, RenameFlags, CWD},
        io::Errno,
    };
    match renameat_with(CWD, temporary, CWD, path, RenameFlags::NOREPLACE) {
        Ok(()) | Err(Errno::EXIST) => Ok(()),
        Err(Errno::INVAL | Errno::NOSYS | Errno::NOTSUP) => match fs::hard_link(temporary, path) {
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
            other => other,
        },
        Err(error) => Err(error.into()),
    }
}

/// Strict base64url decoding without padding: only the URL-safe alphabet, no
/// impossible length and no stray bits in the last character.
pub fn b64url_decode(text: &str) -> Option<Vec<u8>> {
    if text.len() % 4 == 1 {
        return None;
    }
    let mut bits = 0_u32;
    let mut count = 0;
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    for c in text.bytes() {
        let value = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' => 62,
            b'_' => 63,
            _ => return None,
        };
        bits = (bits << 6) | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
        bits &= (1 << count) - 1;
    }
    (bits == 0).then_some(out)
}

pub struct Vapid {
    pair: EcdsaKeyPair,
}

impl Vapid {
    /// Load the installation's key, creating it once. The key is written to a
    /// private temporary file and published without replacing (see
    /// `publish`), so a reader never sees a half-written key and concurrent
    /// first starts agree on one key. Loading applies the custody rules of
    /// `private_file`: a regular file opened without following links or
    /// blocking, one link, owned by this user and closed to group and others.
    pub fn load_or_create(home: &Path) -> Result<Self, &'static str> {
        let path = home.join(KEY_FILE);
        let rng = SystemRandom::new();
        if !path_exists(&path)? {
            let document = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
                .map_err(|_| "push key generation failed")?;
            let temporary = home.join(format!(".{KEY_FILE}.{}", uuid::Uuid::new_v4()));
            let written = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)
                .and_then(|mut file| {
                    file.write_all(document.as_ref())?;
                    file.sync_all()
                })
                .and_then(|()| publish(&temporary, &path));
            let _ = fs::remove_file(&temporary);
            written.map_err(|_| "push key cannot be created")?;
        }
        let mut tries = 0;
        let bytes = loop {
            match read_private(&path)? {
                Custody::Key(bytes) => break bytes,
                Custody::ExtraLink if tries < LINK_SETTLE_TRIES => {
                    tries += 1;
                    std::thread::sleep(LINK_SETTLE_STEP);
                }
                Custody::ExtraLink => return Err("push key must be a private file of this user"),
            }
        };
        let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &bytes, &rng)
            .map_err(|_| "push key is invalid")?;
        Ok(Self { pair })
    }

    /// The public key browsers subscribe with (uncompressed P-256 point).
    pub fn public_key(&self) -> String {
        b64url(self.pair.public_key().as_ref())
    }

    /// `Authorization` header value for one push service (RFC 8292): a JWT
    /// (ES256) for `audience` (the push service origin) and the public key.
    pub fn authorization(
        &self,
        audience: &str,
        subject: &str,
        expires_at: u64,
    ) -> Result<String, &'static str> {
        let header = b64url(br#"{"typ":"JWT","alg":"ES256"}"#);
        let claims = serde_json::json!({ "aud": audience, "exp": expires_at, "sub": subject });
        let signing_input = format!("{header}.{}", b64url(claims.to_string().as_bytes()));
        let signature = self
            .pair
            .sign(&SystemRandom::new(), signing_input.as_bytes())
            .map_err(|_| "push signature failed")?;
        Ok(format!(
            "vapid t={signing_input}.{}, k={}",
            b64url(signature.as_ref()),
            self.public_key()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{UnparsedPublicKey, ECDSA_P256_SHA256_FIXED};
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn home() -> std::path::PathBuf {
        let root = std::env::temp_dir().join(format!("push-vapid-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        root
    }
    fn decode(text: &str) -> Vec<u8> {
        b64url_decode(text).expect("base64url")
    }

    #[test]
    fn base64url_matches_known_vectors() {
        for (input, expected) in [
            (&b""[..], ""),
            (b"f", "Zg"),
            (b"fo", "Zm8"),
            (b"foo", "Zm9v"),
            (b"foob", "Zm9vYg"),
            (&[0xfb, 0xff][..], "-_8"),
        ] {
            assert_eq!(b64url(input), expected);
            assert_eq!(decode(expected), input);
        }
        for refused in ["Z", "Zh", "Zm9=", "Zm9v+", "Zm 9v", "Zm/v"] {
            assert_eq!(b64url_decode(refused), None, "{refused}");
        }
    }

    #[test]
    fn the_key_is_created_once_private_and_reloaded() {
        let root = home();
        let first = Vapid::load_or_create(&root).unwrap();
        let mode = fs::metadata(root.join(KEY_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        let public = decode(&first.public_key());
        assert_eq!(
            (public.len(), public[0]),
            (65, 0x04),
            "uncompressed P-256 point"
        );
        let again = Vapid::load_or_create(&root).unwrap();
        assert_eq!(again.public_key(), first.public_key());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_shared_or_aliased_key_file_is_refused() {
        let root = home();
        Vapid::load_or_create(&root).unwrap();
        let path = root.join(KEY_FILE);
        // A symlink to a valid private key is still refused.
        let other = home();
        std::os::unix::fs::symlink(&path, other.join(KEY_FILE)).unwrap();
        assert!(Vapid::load_or_create(&other).is_err());
        // So is a second hard link to it, in either place.
        let third = home();
        fs::hard_link(&path, third.join(KEY_FILE)).unwrap();
        assert!(Vapid::load_or_create(&third).is_err());
        assert!(Vapid::load_or_create(&root).is_err());
        fs::remove_file(third.join(KEY_FILE)).unwrap();
        assert!(Vapid::load_or_create(&root).is_ok());
        // And a key readable by others.
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(Vapid::load_or_create(&root).is_err());
        for dir in [root, other, third] {
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn concurrent_first_starts_agree_on_one_key_and_leave_no_temporary_file() {
        for _round in 0..25 {
            let root = home();
            let start = std::sync::Barrier::new(16);
            let keys: Vec<String> = std::thread::scope(|scope| {
                let workers: Vec<_> = (0..16)
                    .map(|_| {
                        scope.spawn(|| {
                            start.wait();
                            Vapid::load_or_create(&root).unwrap().public_key()
                        })
                    })
                    .collect();
                workers.into_iter().map(|w| w.join().unwrap()).collect()
            });
            assert!(keys.windows(2).all(|pair| pair[0] == pair[1]));
            let names: Vec<_> = fs::read_dir(&root)
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .collect();
            assert_eq!(names, [KEY_FILE]);
            assert_eq!(fs::metadata(root.join(KEY_FILE)).unwrap().nlink(), 1);
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn a_fifo_in_place_of_the_key_is_refused_without_hanging() {
        use rustix::fs::{mknodat, FileType, Mode, CWD};
        let root = home();
        mknodat(
            CWD,
            root.join(KEY_FILE),
            FileType::Fifo,
            Mode::from_raw_mode(0o600),
            0,
        )
        .unwrap();
        let (sender, receiver) = std::sync::mpsc::channel();
        let path = root.clone();
        std::thread::spawn(move || {
            let _ = sender.send(Vapid::load_or_create(&path).is_err());
        });
        let refused = receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("loading the key must not block on a FIFO");
        assert!(refused);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_second_link_is_waited_out_briefly_but_never_accepted() {
        let root = home();
        Vapid::load_or_create(&root).unwrap();
        let path = root.join(KEY_FILE);
        let extra = root.join("extra-link");
        // A creator on a filesystem without RENAME_NOREPLACE drops its
        // temporary link at once: the reader waits and then loads.
        fs::hard_link(&path, &extra).unwrap();
        let remover = {
            let extra = extra.clone();
            std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(60));
                fs::remove_file(extra).unwrap();
            })
        };
        assert!(Vapid::load_or_create(&root).is_ok());
        remover.join().unwrap();
        // A link that stays is refused after the bounded wait.
        fs::hard_link(&path, &extra).unwrap();
        let started = std::time::Instant::now();
        assert!(Vapid::load_or_create(&root).is_err());
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_authorization_is_a_verifiable_es256_jwt_for_its_audience() {
        let root = home();
        let vapid = Vapid::load_or_create(&root).unwrap();
        let header = vapid
            .authorization(
                "https://push.example.test",
                "https://orkestr.example.test",
                1_900_000_000,
            )
            .unwrap();
        let (token, key) = header
            .strip_prefix("vapid t=")
            .unwrap()
            .split_once(", k=")
            .unwrap();
        assert_eq!(key, vapid.public_key());
        let parts: Vec<_> = token.split('.').collect();
        assert_eq!(parts.len(), 3);
        let head: serde_json::Value = serde_json::from_slice(&decode(parts[0])).unwrap();
        assert_eq!(head["alg"], "ES256");
        let claims: serde_json::Value = serde_json::from_slice(&decode(parts[1])).unwrap();
        assert_eq!(claims["aud"], "https://push.example.test");
        assert_eq!(claims["exp"], 1_900_000_000);
        let signature = decode(parts[2]);
        assert_eq!(signature.len(), 64, "fixed-length r||s");
        let public = UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, decode(key));
        public
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .expect("signature verifies with the public key");
        assert!(public.verify(b"tampered", &signature).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
