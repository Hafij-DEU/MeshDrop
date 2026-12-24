use base64::{engine::general_purpose::URL_SAFE_NO_PAD as BASE64, Engine};
use ring::{
    hmac,
    rand::{SecureRandom, SystemRandom},
    signature,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    env,
    error::Error,
    fs,
    io::{self, Read, Write},
    net::{Shutdown, UdpSocket},
    os::unix::{
        fs::{MetadataExt, PermissionsExt},
        net::{UnixListener, UnixStream},
    },
    path::{Path, PathBuf},
    process::{Command, ExitCode},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

mod greeter;
mod lockscreen;
mod keyring;

use keyring::Keyring;
use zeroize::Zeroizing;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const PORT: u16 = 47301;
const MAX_PACKET: usize = 2048;
const BOOT_WINDOW: u64 = 300;
const APPROVAL_WINDOW: u64 = 90;
const SIGN_CONTEXT: &str = "meshdrop-phone-login-v1\napprove\n";
const ROOT: &str = "/opt/MeshDrop/resources/phone-login";
const RUNTIME: &str = "/run/meshdrop-phone-login";
const STATE: &str = "/var/lib/meshdrop-phone-login";
const UNIT: &str = "meshdrop-phone-login.service";
const PAM: &str = "/etc/pam.d/gdm-password";
const COMMON_AUTH: &str = "@include common-auth\n";
const PAM_ENTRY: &str = concat!(
    "auth [success=1 default=ignore] pam_exec.so quiet seteuid ",
    "/opt/MeshDrop/resources/phone-login/meshdrop-phone-login verify # MeshDrop phone sign-in\n",
    "auth substack common-auth # MeshDrop phone sign-in\n",
    "auth required pam_permit.so # MeshDrop phone sign-in\n",
);
const PAM_EXEC_LINE: &str = "auth [success=1 default=ignore] pam_exec.so quiet seteuid /opt/MeshDrop/resources/phone-login/meshdrop-phone-login verify # MeshDrop phone sign-in\n";
const PAM_KEYRING_LINE: &str = "auth [success=1 default=ignore] /opt/MeshDrop/resources/phone-login/libpam_meshdrop_phone.so # MeshDrop phone sign-in\n";
const SPKI_P256: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

#[derive(Default, Deserialize, Serialize)]
struct Pairing {
    account: String,
    secret: String,
    expires: u64,
    key: Option<String>,
    #[serde(default)]
    auto_select: bool,
}

#[derive(Default, Deserialize, Serialize)]
struct Boot {
    id: String,
    nonce: String,
    consumed: bool,
    approved_until: u64,
}

#[derive(Deserialize, Serialize)]
struct Envelope {
    body: String,
    mac: String,
}

#[derive(Deserialize)]
struct Request {
    op: String,
    request: String,
    key: Option<String>,
    nonce: Option<String>,
    signature: Option<String>,
    wrapped: Option<String>,
}

struct Broker {
    directory: PathBuf,
    runtime: PathBuf,
    computer: String,
    pair: Pairing,
    boot: Boot,
    keyring: Option<Keyring>,
    approved_credential: Option<String>,
    /// Uptime when the paired account's session locked (lock-screen sign-in), if it is locked.
    lock_started: Option<u64>,
}

fn random_token() -> Result<String> {
    let mut bytes = [0; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Secure randomness unavailable")?;
    Ok(BASE64.encode(bytes))
}

fn signed_packet(secret: &[u8], msg: &Value) -> Result<Vec<u8>> {
    let body = serde_json::to_vec(msg)?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
    Ok(serde_json::to_vec(&Envelope {
        body: BASE64.encode(&body),
        mac: BASE64.encode(hmac::sign(&key, &body)),
    })?)
}

fn unpack(secret: &[u8], packet: &[u8]) -> Result<Request> {
    let envelope: Envelope = serde_json::from_slice(packet)?;
    let body = BASE64.decode(envelope.body)?;
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
    hmac::verify(&key, &body, &BASE64.decode(envelope.mac)?).map_err(|_| "Invalid packet MAC")?;
    Ok(serde_json::from_slice(&body)?)
}

fn verify_signature(spki: &str, encoded: &str, nonce: &str) -> Result<()> {
    let key = BASE64.decode(spki)?;
    let point = key
        .strip_prefix(&SPKI_P256)
        .filter(|point| point.len() == 65)
        .ok_or("Expected a P-256 public key")?;
    let signature = BASE64.decode(encoded)?;
    let message = format!("{SIGN_CONTEXT}{nonce}");
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_ASN1, point)
        .verify(message.as_bytes(), &signature)
        .map_err(|_| "Wrong approval signature".into())
}

fn write_atomic(path: &Path, contents: &[u8], mode: u32) -> Result<()> {
    let mut temp = tempfile::NamedTempFile::new_in(path.parent().ok_or("Missing parent")?)?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(mode))?;
    temp.write_all(contents)?;
    temp.as_file().sync_all()?;
    temp.persist(path)?;
    fs::File::open(path.parent().ok_or("Missing parent")?)?.sync_all()?;
    Ok(())
}

fn read_state<T: Default + serde::de::DeserializeOwned>(path: &Path) -> Result<T> {
    match fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(error.into()),
    }
}

fn uptime() -> Result<u64> {
    let value = fs::read_to_string("/proc/uptime")?;
    Ok(value.split('.').next().ok_or("Missing uptime")?.parse()?)
}

fn unix_time() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

impl Broker {
    fn new(directory: PathBuf, runtime: PathBuf, id: String, computer: String) -> Result<Self> {
        let pair = read_state(&directory.join("pair.json"))?;
        let mut boot: Boot = read_state(&directory.join("boot.json"))?;
        if boot.id != id {
            boot = Boot {
                id,
                nonce: random_token()?,
                ..Boot::default()
            };
        }
        let keyring = Keyring::load(&directory)?;
        let broker = Self {
            directory,
            runtime,
            computer,
            pair,
            boot,
            keyring,
            approved_credential: None,
            lock_started: None,
        };
        broker.save_boot()?;
        broker.status()?;
        Ok(broker)
    }

    fn save_pair(&self) -> Result<()> {
        write_atomic(
            &self.directory.join("pair.json"),
            &serde_json::to_vec(&self.pair)?,
            0o600,
        )
    }

    fn save_boot(&self) -> Result<()> {
        write_atomic(
            &self.directory.join("boot.json"),
            &serde_json::to_vec(&self.boot)?,
            0o600,
        )
    }

    /// The phone may approve during the first minutes after boot, or while the paired account's
    /// screen is locked (only with "Sign in automatically" on).
    fn window_open(&self, now: u64) -> bool {
        now <= BOOT_WINDOW || self.lock_started.is_some()
    }

    /// Each lock of the paired account's session gets a fresh one-time nonce; an approval that
    /// ran out unused gets a fresh one too. Unlocking closes the window again.
    fn refresh_lock(&mut self, now: u64) -> Result<()> {
        let locked = self.pair.auto_select
            && self.pair.key.is_some()
            && session_locked(&self.pair.account);
        let expired = self.boot.approved_until > 0 && now > self.boot.approved_until;
        let rotate = match (locked, self.lock_started) {
            (true, None) => {
                self.lock_started = Some(now);
                now > BOOT_WINDOW || self.boot.consumed || expired
            }
            (true, Some(_)) => !self.boot.consumed && expired,
            (false, Some(_)) => {
                self.lock_started = None;
                if now > BOOT_WINDOW {
                    self.boot.consumed = true;
                    self.boot.approved_until = 0;
                    self.approved_credential = None;
                    self.save_boot()?;
                    self.status()?;
                }
                false
            }
            (false, None) => false,
        };
        if rotate {
            self.boot.nonce = random_token()?;
            self.boot.consumed = false;
            self.boot.approved_until = 0;
            self.approved_credential = None;
            self.save_boot()?;
            self.status()?;
        }
        Ok(())
    }

    fn status(&self) -> Result<()> {
        let approved = self.pair.auto_select
            && self.pair.key.is_some()
            && !self.boot.consumed
            && self.boot.approved_until > 0;
        write_atomic(
            &self.runtime.join("status.json"),
            &serde_json::to_vec(&json!({
                "paired": self.pair.key.is_some(),
                "keyring": self.keyring.is_some(),
                "autoSelect": self.pair.auto_select,
                "approvedAccount": approved.then_some(self.pair.account.as_str()),
                "approvedUntil": if approved { self.boot.approved_until } else { 0 },
            }))?,
            0o644,
        )
    }

    fn admin(&mut self, command: &Value, now: u64) -> Result<Value> {
        let operation = command["op"].as_str().ok_or("Missing action")?;
        let account = command["account"].as_str().ok_or("Missing account")?;
        match operation {
            "enroll" => {
                if self.pair.key.is_some()
                    || (!self.pair.account.is_empty() && self.pair.account != account)
                {
                    return Err("Remove the old pairing from its Ubuntu account first.".into());
                }
                self.pair = Pairing {
                    account: account.into(),
                    secret: random_token()?,
                    expires: unix_time()? + 180,
                    key: None,
                    auto_select: false,
                };
                self.save_pair()?;
                self.boot.consumed = true;
                self.save_boot()?;
                self.status()?;
                Ok(json!({"code":self.pair.secret}))
            }
            "forget" => {
                if !self.pair.account.is_empty() && self.pair.account != account {
                    return Err("The paired Ubuntu account must remove this pairing.".into());
                }
                Keyring::forget(&self.directory)?;
                self.keyring = None;
                self.approved_credential = None;
                self.pair = Pairing::default();
                self.save_pair()?;
                self.boot.consumed = true;
                self.save_boot()?;
                self.status()?;
                Ok(json!({"ok":true}))
            }
            "keyring-on" | "keyring-off" => {
                if self.pair.key.is_none() || account != self.pair.account {
                    return Err("Pair this Ubuntu account with the phone first.".into());
                }
                if operation == "keyring-on" {
                    if self.keyring.is_none() {
                        self.keyring = Some(Keyring::create(&self.directory)?);
                    }
                } else {
                    Keyring::forget(&self.directory)?;
                    self.keyring = None;
                    self.approved_credential = None;
                }
                self.status()?;
                Ok(json!({"ok": true}))
            }
            "auto-select-on" | "auto-select-off" => {
                if self.pair.key.is_none() || account != self.pair.account {
                    return Err("Pair this Ubuntu account with the phone first.".into());
                }
                self.pair.auto_select = operation == "auto-select-on";
                self.save_pair()?;
                self.status()?;
                Ok(json!({"ok":true}))
            }
            "consume" | "consume-keyring" => {
                let ok = account == self.pair.account
                    && self.pair.key.is_some()
                    && !self.boot.consumed
                    && self.boot.approved_until > 0
                    && now <= self.boot.approved_until;
                if ok {
                    self.boot.consumed = true;
                    self.save_boot()?;
                }
                if ok {
                    let _ = self.status();
                }
                let mut reply = json!({"ok":ok});
                if ok {
                    if let (Some(wrapped), Some(keyring)) =
                        (self.approved_credential.take(), &self.keyring)
                    {
                        if operation == "consume-keyring" {
                            if let Ok(password) = keyring.decrypt(&wrapped) {
                                reply["token"] = json!(BASE64.encode(&*password));
                            }
                        }
                    }
                }
                Ok(reply)
            }
            _ => Err("Unknown local request".into()),
        }
    }

    fn network(&mut self, data: &[u8], now: u64) -> Result<Option<Vec<u8>>> {
        if self.pair.secret.is_empty() {
            return Ok(None);
        }
        let secret = BASE64.decode(&self.pair.secret)?;
        let request = unpack(&secret, data)?;
        if BASE64.decode(&request.request)?.len() != 16 {
            return Ok(None);
        }
        let mut reply = json!({"request":request.request, "op":request.op, "pc":self.computer});
        match request.op.as_str() {
            "pair" => {
                let key = request.key.ok_or("Missing enrollment key")?;
                let proof = request.signature.ok_or("Missing enrollment proof")?;
                verify_signature(&key, &proof, &request.request)?;
                if self.pair.key.as_deref() != Some(key.as_str()) {
                    if self.pair.key.is_some() || unix_time()? >= self.pair.expires {
                        return Ok(None);
                    }
                    self.pair.key = Some(key);
                    self.save_pair()?;
                    self.status()?;
                }
                reply["ok"] = json!(true);
            }
            "poll" if self.pair.key.is_some() => {
                if self.window_open(now) && !self.boot.consumed && self.boot.approved_until == 0 {
                    reply["nonce"] = json!(self.boot.nonce);
                    if let Some(keyring) = &self.keyring {
                        reply["keyring"] = json!(keyring.id);
                    }
                }
            }
            "keyring-config" if self.pair.key.is_some() => {
                if let Some(keyring) = &self.keyring {
                    reply["keyring"] = json!(keyring.id);
                    reply["public"] = json!(keyring.public);
                }
            }
            "approve" => {
                let key = self.pair.key.as_deref().ok_or("Pairing required")?;
                if self.boot.consumed
                    || !self.window_open(now)
                    || request.nonce.as_deref() != Some(self.boot.nonce.as_str())
                {
                    return Ok(None);
                }
                let signed = match &request.wrapped {
                    Some(wrapped) => {
                        if wrapped.len() != 342 || self.keyring.is_none() {
                            return Ok(None);
                        }
                        format!("{}\nkeyring\n{}", self.boot.nonce, wrapped)
                    }
                    None => self.boot.nonce.clone(),
                };
                verify_signature(
                    key,
                    &request.signature.ok_or("Missing approval proof")?,
                    &signed,
                )?;
                if self.boot.approved_until == 0 {
                    self.approved_credential = request.wrapped;
                    self.boot.approved_until = if self.lock_started.is_some() {
                        now + APPROVAL_WINDOW
                    } else {
                        (now + APPROVAL_WINDOW).min(BOOT_WINDOW)
                    };
                    self.save_boot()?;
                    let _ = self.status();
                }
                reply["ok"] = json!(now <= self.boot.approved_until);
            }
            _ => return Ok(None),
        }
        Ok(Some(signed_packet(&secret, &reply)?))
    }
}

fn daemon() -> Result<()> {
    let state = PathBuf::from(env::var_os("STATE_DIRECTORY").unwrap_or_else(|| STATE.into()));
    let runtime = PathBuf::from(env::var_os("RUNTIME_DIRECTORY").unwrap_or_else(|| RUNTIME.into()));
    let boot_id = fs::read_to_string("/proc/sys/kernel/random/boot_id")?
        .trim()
        .to_owned();
    let computer = fs::read_to_string("/etc/hostname")?
        .trim()
        .chars()
        .take(64)
        .collect();
    let mut broker = Broker::new(state, runtime.clone(), boot_id, computer)?;
    let endpoint = runtime.join("control");
    match fs::remove_file(&endpoint) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let local = UnixListener::bind(&endpoint)?;
    fs::set_permissions(endpoint, fs::Permissions::from_mode(0o600))?;
    local.set_nonblocking(true)?;
    let udp = UdpSocket::bind(("0.0.0.0", PORT))?;
    udp.set_read_timeout(Some(Duration::from_millis(150)))?;
    let mut buffer = [0; MAX_PACKET + 1];
    let mut lock_checked = std::time::Instant::now() - Duration::from_secs(10);
    loop {
        if lock_checked.elapsed() >= Duration::from_secs(2) {
            lock_checked = std::time::Instant::now();
            let _ = broker.refresh_lock(uptime()?);
        }
        if let Ok((mut client, _)) = local.accept() {
            let result = serve_local(&mut broker, &mut client);
            if let Err(error) = result {
                let _ =
                    client.write_all(&serde_json::to_vec(&json!({"error": error.to_string()}))?);
            }
        }
        if let Ok((count, peer)) = udp.recv_from(&mut buffer) {
            if count <= MAX_PACKET {
                if let Ok(Some(reply)) = broker.network(&buffer[..count], uptime()?) {
                    let _ = udp.send_to(&reply, peer);
                }
            }
        }
    }
}

/// Whether a graphical session of `account` shows the lock screen (logind LockedHint).
fn session_locked(account: &str) -> bool {
    let Ok(out) = Command::new("/usr/bin/loginctl")
        .args(["list-sessions", "--no-legend", "--no-pager"])
        .output()
    else {
        return false;
    };
    String::from_utf8_lossy(&out.stdout).lines().any(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        fields.len() >= 6
            && fields[2] == account
            && fields[5] == "user"
            && Command::new("/usr/bin/loginctl")
                .args(["show-session", fields[0], "-p", "LockedHint", "--value"])
                .output()
                .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "yes")
    })
}

fn serve_local(broker: &mut Broker, client: &mut UnixStream) -> Result<()> {
    client.set_read_timeout(Some(Duration::from_millis(500)))?;
    client.set_write_timeout(Some(Duration::from_millis(500)))?;
    let mut input = Vec::new();
    client.take(MAX_PACKET as u64).read_to_end(&mut input)?;
    let mut result = broker.admin(&serde_json::from_slice(&input)?, uptime()?)?;
    let response = Zeroizing::new(serde_json::to_vec(&result)?);
    if let Some(Value::String(token)) = result.as_object_mut().and_then(|obj| obj.get_mut("token"))
    {
        use zeroize::Zeroize;
        token.zeroize();
    }
    client.write_all(&response)?;
    Ok(())
}

fn control(op: &str, account: &str) -> Result<Value> {
    let mut client = UnixStream::connect(Path::new(RUNTIME).join("control"))?;
    client.set_read_timeout(Some(Duration::from_millis(1500)))?;
    client.set_write_timeout(Some(Duration::from_millis(500)))?;
    client.write_all(&serde_json::to_vec(&json!({"op":op, "account":account}))?)?;
    client.shutdown(Shutdown::Write)?;
    let mut bytes = Vec::new();
    client.take(MAX_PACKET as u64).read_to_end(&mut bytes)?;
    let result: Value = serde_json::from_slice(&bytes)?;
    if let Some(error) = result["error"].as_str() {
        return Err(error.to_owned().into());
    }
    Ok(result)
}

fn local_account(uid: u32) -> Result<String> {
    if uid < 1000 {
        return Err("Select a local Ubuntu user account.".into());
    }
    fs::read_to_string("/etc/passwd")?
        .lines()
        .find_map(|line| {
            let cells: Vec<_> = line.split(':').take(3).collect();
            (cells.len() == 3 && cells[2].parse::<u32>() == Ok(uid)).then(|| cells[0].to_owned())
        })
        .ok_or_else(|| "The user is not a local Ubuntu account.".into())
}

fn account_has_password(account: &str) -> Result<bool> {
    let shadow = fs::read_to_string("/etc/shadow")?;
    Ok(shadow.lines().any(|line| {
        let mut fields = line.split(':');
        fields.next() == Some(account)
            && fields
                .next()
                .is_some_and(|hash| !hash.is_empty() && !hash.starts_with(['!', '*']))
    }))
}

fn trusted(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.uid() != 0 || metadata.mode() & 0o022 != 0 || metadata.file_type().is_symlink() {
        return Err(format!("Ubuntu does not protect {}", path.display()).into());
    }
    Ok(())
}

fn pam_config(current: &str) -> Result<Option<String>> {
    if current.contains("# MeshDrop phone sign-in") {
        let upgraded = PAM_ENTRY.replace(PAM_EXEC_LINE, PAM_KEYRING_LINE);
        if (current.matches(PAM_ENTRY).count() + current.matches(&upgraded).count()) != 1
            || current.matches("# MeshDrop phone sign-in").count() != 3
        {
            return Err("The MeshDrop GDM entry was modified.".into());
        }
        return Ok(None);
    }
    if current.matches(COMMON_AUTH).count() != 1
        || !current.lines().any(|line| {
            line.split_whitespace().collect::<Vec<_>>() == ["auth", "requisite", "pam_nologin.so"]
        })
    {
        return Err("This GDM password configuration does not support phone sign-in.".into());
    }
    Ok(Some(current.replace(COMMON_AUTH, PAM_ENTRY)))
}

fn systemctl(args: &[&str]) -> Result<()> {
    if Command::new("/usr/bin/systemctl")
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()?
        .success()
    {
        return Ok(());
    }
    Err("Ubuntu could not start Reefora Drop’s boot service.".into())
}

fn enroll(account: &str) -> Result<Value> {
    let script = Path::new(ROOT).join("meshdrop-phone-login");
    if env::current_exe()? != script
        || !fs::read_to_string("/etc/os-release")?
            .lines()
            .any(|line| line == "ID=ubuntu")
    {
        return Err("Install the Reefora Drop Ubuntu package to enable phone sign-in.".into());
    }
    for path in script.ancestors().filter(|path| *path != Path::new("/")) {
        trusted(path)?;
    }
    let pam = Path::new(PAM);
    let service = Path::new(ROOT).join(UNIT);
    for path in [
        &*service,
        pam,
        Path::new("/etc/pam.d"),
        Path::new("/etc/systemd/system"),
    ] {
        trusted(path)?;
    }
    if !account_has_password(account)? {
        return Err("The Ubuntu account needs an enabled password.".into());
    }
    let original = fs::read_to_string(pam)?;
    let configuration = pam_config(&original)?;
    let mode = fs::metadata(pam)?.mode() & 0o777;
    write_atomic(
        &Path::new("/etc/systemd/system").join(UNIT),
        &fs::read(service)?,
        0o644,
    )?;
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", "--now", UNIT])?;
    for _ in 0..25 {
        if Path::new(RUNTIME).join("control").exists() {
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let response = control("enroll", account)?;
    if let Some(configuration) = configuration {
        if fs::read_to_string(pam)? != original {
            return Err("GDM settings changed while setting up phone sign-in.".into());
        }
        write_atomic(pam, configuration.as_bytes(), mode)?;
    }
    Ok(response)
}

fn enable_keyring(account: &str) -> Result<Value> {
    let module = Path::new(ROOT).join("libpam_meshdrop_phone.so");
    for path in module.ancestors() {
        trusted(path)?;
    }
    trusted(Path::new("/etc/pam.d"))?;
    let pam = Path::new(PAM);
    trusted(pam)?;
    let original = fs::read_to_string(pam)?;
    if pam_config(&original)?.is_some() {
        return Err("Enable and pair Phone sign-in before enabling keyring unlock.".into());
    }
    let response = control("keyring-on", account)?;
    if original.contains(PAM_EXEC_LINE) {
        let mode = fs::metadata(pam)?.mode() & 0o777;
        if fs::read_to_string(pam)? != original {
            return Err("GDM settings changed while enabling keyring unlock.".into());
        }
        write_atomic(
            pam,
            original.replace(PAM_EXEC_LINE, PAM_KEYRING_LINE).as_bytes(),
            mode,
        )?;
    }
    Ok(response)
}

fn authorize_local_gdm() -> Result<bool> {
    let account = env::var("PAM_USER").unwrap_or_default();
    if env::var("PAM_SERVICE").as_deref() != Ok("gdm-password")
        || env::var("PAM_TYPE").as_deref() != Ok("auth")
        || !env::var("PAM_RHOST").unwrap_or_default().is_empty()
        || env::var("XDG_SEAT").as_deref() != Ok("seat0")
        || !account_has_password(&account)?
    {
        return Ok(false);
    }
    Ok(control("consume", &account)?["ok"] == true)
}

fn execute(action: &str) -> Result<bool> {
    if action == "daemon" {
        daemon()?;
        return Ok(true);
    }
    // Administrative and PAM commands are only available in the root-owned process.
    if unsafe { libc::geteuid() } != 0 {
        return Ok(false);
    }
    if action == "verify" {
        return authorize_local_gdm();
    }
    let account = local_account(env::var("PKEXEC_UID")?.parse()?)?;
    let value = match action {
        "enroll" => enroll(&account)?,
        "forget" => control("forget", &account)?,
        "keyring-on" => enable_keyring(&account)?,
        "keyring-off" => control("keyring-off", &account)?,
        "auto-select-on" if account_has_password(&account)? => {
            greeter::install()?;
            // The lock screen is optional: login-screen sign-in still works without it.
            if let Err(error) = lockscreen::install() {
                eprintln!("{error}");
            }
            control(action, &account)?
        }
        "auto-select-off" => control(action, &account)?,
        _ => return Ok(false),
    };
    println!("{}", serde_json::to_string(&value)?);
    Ok(true)
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args().collect();
    if let [_, action, directory] = args.as_slice() {
        if action == "greeter-prepare" || action == "unlock-prepare" {
            let prepared = if action == "greeter-prepare" {
                greeter::prepare(Path::new(directory))
            } else {
                lockscreen::prepare(Path::new(directory))
            };
            return match prepared {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => {
                    eprintln!("{error}");
                    ExitCode::FAILURE
                }
            };
        }
    }
    if args.len() != 2 {
        return ExitCode::FAILURE;
    }
    match execute(&args[1]) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            if args[1] != "verify" {
                eprintln!("{error}");
            }
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_ASN1_SIGNING};
    use std::process::Stdio;

    fn request_id() -> String {
        BASE64.encode([7_u8; 16])
    }

    fn send(broker: &mut Broker, message: Value, now: u64) -> Result<Option<Value>> {
        let secret = BASE64.decode(&broker.pair.secret)?;
        let encoded = signed_packet(&secret, &message)?;
        broker
            .network(&encoded, now)?
            .map(|response| -> Result<Value> {
                let envelope: Envelope = serde_json::from_slice(&response)?;
                let body = BASE64.decode(envelope.body)?;
                let key = hmac::Key::new(hmac::HMAC_SHA256, &secret);
                hmac::verify(&key, &body, &BASE64.decode(envelope.mac)?)
                    .map_err(|_| "Invalid test reply")?;
                Ok(serde_json::from_slice(&body)?)
            })
            .transpose()
    }

    fn sign(key: &EcdsaKeyPair, nonce: &str) -> String {
        BASE64.encode(
            key.sign(
                &SystemRandom::new(),
                format!("{SIGN_CONTEXT}{nonce}").as_bytes(),
            )
            .unwrap(),
        )
    }

    #[test]
    fn sign_in_requires_signature_for_this_boot_and_can_be_consumed_once() -> Result<()> {
        let state = tempfile::tempdir()?;
        let runtime = tempfile::tempdir()?;
        let make_broker = |id: &str| {
            Broker::new(
                state.path().into(),
                runtime.path().into(),
                id.into(),
                "Test PC".into(),
            )
        };
        let mut broker = make_broker("boot-before-enrollment")?;
        broker.admin(&json!({"op":"enroll","account":"alice"}), 350)?;

        let random = SystemRandom::new();
        let private =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).unwrap();
        let key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, private.as_ref(), &random)
                .unwrap();
        let mut public_key = SPKI_P256.to_vec();
        public_key.extend_from_slice(key.public_key().as_ref());
        let pair = json!({"op":"pair","request":request_id(),"key":BASE64.encode(public_key),"signature":sign(&key,&request_id())});
        assert_eq!(send(&mut broker, pair, 365)?.unwrap()["ok"], true);

        let mut broker = make_broker("next-boot")?;
        let read_status = || -> Result<Value> { read_state(&runtime.path().join("status.json")) };
        assert_eq!(read_status()?["autoSelect"], false);
        assert!(broker
            .admin(&json!({"op":"auto-select-on","account":"bob"}), 49)
            .is_err());
        broker.admin(&json!({"op":"auto-select-on","account":"alice"}), 49)?;
        assert_eq!(read_status()?["autoSelect"], true);
        assert!(read_status()?["approvedAccount"].is_null());
        let poll = json!({"op":"poll","request":request_id()});
        let challenge = send(&mut broker, poll.clone(), 50)?.unwrap();
        let nonce = challenge["nonce"].as_str().unwrap();
        let consume = |account: &str| json!({"op":"consume","account":account});
        assert_eq!(broker.admin(&consume("alice"), 50)?["ok"], false);
        let wrong_signature = json!({"op":"approve","nonce":nonce,"request":request_id(),"signature":sign(&key,"wrong boot")});
        assert!(send(&mut broker, wrong_signature, 50).is_err());
        let approval = json!({"op":"approve","nonce":nonce,"request":request_id(),"signature":sign(&key,nonce)});
        let invalid_mac = signed_packet(&[0; 32], &approval)?;
        assert!(broker.network(&invalid_mac, 50).is_err());
        assert!(read_status()?["approvedAccount"].is_null());
        assert_eq!(
            send(&mut broker, approval.clone(), 50)?.unwrap()["ok"],
            true
        );
        assert_eq!(read_status()?["approvedAccount"], "alice");
        assert_eq!(read_status()?["approvedUntil"], 50 + APPROVAL_WINDOW);
        assert_eq!(broker.admin(&consume("bob"), 50)?["ok"], false);
        assert_eq!(broker.admin(&consume("alice"), 52)?["ok"], true);
        assert!(read_status()?["approvedAccount"].is_null());
        assert_eq!(broker.admin(&consume("alice"), 52)?["ok"], false);
        assert!(send(&mut broker, approval.clone(), 54)?.is_none());

        let mut broker = make_broker("another-boot")?;
        assert!(send(&mut broker, approval, 55)?.is_none());
        assert!(send(&mut broker, poll, BOOT_WINDOW + 1)?.unwrap()["nonce"].is_null());
        Ok(())
    }

    #[test]
    fn optional_keyring_password_requires_the_same_approval_signature() -> Result<()> {
        let state = tempfile::tempdir()?;
        let runtime = tempfile::tempdir()?;
        let mut broker = Broker::new(
            state.path().into(),
            runtime.path().into(),
            "test-boot".into(),
            "Test PC".into(),
        )?;
        broker.pair.account = "alice".into();
        broker.pair.secret = random_token()?;
        let random = SystemRandom::new();
        let private =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &random).unwrap();
        let key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, private.as_ref(), &random)
                .unwrap();
        let mut signature_pub = SPKI_P256.to_vec();
        signature_pub.extend_from_slice(key.public_key().as_ref());
        broker.pair.key = Some(BASE64.encode(signature_pub));
        let config = json!({"op":"keyring-config","request":request_id()});
        assert!(send(&mut broker, config.clone(), 30)?.unwrap()["public"].is_null());
        broker.admin(&json!({"op":"keyring-on","account":"alice"}), 30)?;
        let response = send(&mut broker, config, 35)?.unwrap();
        let rsa_pub = state.path().join("test-public.der");
        fs::write(
            &rsa_pub,
            BASE64.decode(response["public"].as_str().unwrap())?,
        )?;
        let mut cmd = Command::new("/usr/bin/openssl")
            .args([
                "pkeyutl",
                "-encrypt",
                "-pubin",
                "-keyform",
                "DER",
                "-inkey",
                rsa_pub.to_str().unwrap(),
                "-pkeyopt",
                "rsa_padding_mode:oaep",
                "-pkeyopt",
                "rsa_oaep_md:sha256",
                "-pkeyopt",
                "rsa_mgf1_md:sha256",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        cmd.stdin
            .take()
            .unwrap()
            .write_all(b"synthetic-keyring-password")?;
        let encrypted = cmd.wait_with_output()?;
        assert!(encrypted.status.success());
        let wrapped = BASE64.encode(encrypted.stdout);
        let nonce = broker.boot.nonce.clone();
        let unbound = json!({"op":"approve","request":request_id(),"nonce":nonce,"wrapped":wrapped,
            "signature":sign(&key,&nonce)});
        assert!(send(&mut broker, unbound, 40).is_err());
        let signed = format!("{nonce}\nkeyring\n{wrapped}");
        let bound = json!({"op":"approve","request":request_id(),"nonce":nonce,"wrapped":wrapped,
            "signature":sign(&key,&signed)});
        assert_eq!(send(&mut broker, bound, 40)?.unwrap()["ok"], true);
        let consume = json!({"op":"consume-keyring","account":"alice"});
        let token = broker.admin(&consume, 41)?;
        assert_eq!(
            BASE64.decode(token["token"].as_str().unwrap())?,
            b"synthetic-keyring-password"
        );
        assert_eq!(broker.admin(&consume, 42)?["ok"], false);
        assert!(broker
            .admin(&json!({"op":"keyring-off","account":"bob"}), 43)
            .is_err());
        broker.admin(&json!({"op":"keyring-off","account":"alice"}), 43)?;
        assert!(!state.path().join("keyring-private.pem").exists());
        Ok(())
    }

    #[test]
    fn gdm_entry_keeps_common_auth_and_avoids_duplicate_entries() -> Result<()> {
        let original = "#%PAM-1.0\nauth requisite pam_nologin.so\n@include common-auth\n@include common-account\n";
        let updated = pam_config(original)?.unwrap();
        assert!(updated.contains(PAM_ENTRY));
        assert!(updated.contains("@include common-account\n"));
        assert!(pam_config(&updated)?.is_none());
        assert!(pam_config("auth required pam_permit.so\n").is_err());
        Ok(())
    }
}
