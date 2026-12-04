//! The elevated Windows sandbox's one-time setup and the node's check that it is done (SPEC
//! `FR-X9l`). Adapted from codex-rs `windows-sandbox-rs` at rust-v0.167.0 (Apache-2.0,
//! <https://github.com/openai/codex>): `setup_provisioning.rs` and
//! `setup_provisioning/sandbox_users.rs` (the sandbox group and accounts, `ensure_local_user`,
//! `random_password`, the DPAPI-protected users file and the setup marker written last),
//! `setup.rs` (`is_elevated`, `SetupMarker::version_matches`), `hide_users.rs`
//! (`hide_users_in_winlogon`) and `wfp.rs` (through [`super::wfp`]).

use std::ffi::c_void;
use std::io;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    LocalFree, ERROR_ALIAS_EXISTS, ERROR_INSUFFICIENT_BUFFER, ERROR_MEMBER_IN_ALIAS,
    ERROR_MEMBER_NOT_IN_ALIAS, ERROR_SUCCESS, HLOCAL,
};
use windows_sys::Win32::NetworkManagement::NetManagement::{
    NERR_GroupExists, NERR_Success, NERR_UserExists, NetLocalGroupAdd, NetLocalGroupAddMembers,
    NetLocalGroupDelMembers, NetUserAdd, NetUserDel, LOCALGROUP_INFO_1, LOCALGROUP_MEMBERS_INFO_3,
    UF_DONT_EXPIRE_PASSWD, UF_SCRIPT, USER_INFO_1, USER_PRIV_USER,
};
use windows_sys::Win32::Security::Authentication::Identity::{
    LsaAddAccountRights, LsaClose, LsaNtStatusToWinError, LsaOpenPolicy, LSA_HANDLE,
    LSA_OBJECT_ATTRIBUTES, LSA_UNICODE_STRING, POLICY_CREATE_ACCOUNT, POLICY_LOOKUP_NAMES,
};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows_sys::Win32::Security::Cryptography::{
    BCryptGenRandom, CryptProtectData, CryptUnprotectData, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
    CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
};
use windows_sys::Win32::Security::{
    CheckTokenMembership, CreateWellKnownSid, LookupAccountNameW, LookupAccountSidW,
    WinBuiltinAdministratorsSid, SECURITY_MAX_SID_SIZE, SID_NAME_USE,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_DWORD,
    REG_OPTION_NON_VOLATILE,
};

use super::sid::LocalSid;
use super::{acl, wfp, wide};

/// The setup version this node needs; a node whose files carry another asks for the setup again.
pub const SETUP_VERSION: u32 = 3;

/// Every sandbox account is in this group; deny-read ACEs name it.
pub const USERS_GROUP: &str = "EmberSandboxUsers";
/// The accounts of runs that read everything; the persistent read grants name this group.
pub const READERS_GROUP: &str = "EmberSandboxReaders";

/// The `Users` group, by SID (its name is localized).
const BUILTIN_USERS: &str = "S-1-5-32-545";

/// The four sandbox accounts: (network, reads everything).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Account {
    /// Network off, reads everything.
    Offline,
    /// Network on, reads everything.
    Online,
    /// Network off, reads only its entries.
    LimitedOffline,
    /// Network on, reads only its entries.
    LimitedOnline,
}

impl Account {
    pub const ALL: [Account; 4] = [
        Account::Offline,
        Account::Online,
        Account::LimitedOffline,
        Account::LimitedOnline,
    ];

    /// The account a run uses.
    pub fn for_run(network: bool, read_all: bool) -> Account {
        match (network, read_all) {
            (false, true) => Account::Offline,
            (true, true) => Account::Online,
            (false, false) => Account::LimitedOffline,
            (true, false) => Account::LimitedOnline,
        }
    }

    /// The local account's name (at most 20 characters, the SAM limit).
    pub fn username(self) -> &'static str {
        match self {
            Account::Offline => "EmberSandboxOffline",
            Account::Online => "EmberSandboxOnline",
            Account::LimitedOffline => "EmberLimitedOffline",
            Account::LimitedOnline => "EmberLimitedOnline",
        }
    }

    /// Its name in the supervisor's arguments.
    pub fn arg(self) -> &'static str {
        match self {
            Account::Offline => "offline",
            Account::Online => "online",
            Account::LimitedOffline => "limited-offline",
            Account::LimitedOnline => "limited-online",
        }
    }

    pub fn from_arg(arg: &str) -> Option<Account> {
        Account::ALL.into_iter().find(|a| a.arg() == arg)
    }

    pub fn network(self) -> bool {
        matches!(self, Account::Online | Account::LimitedOnline)
    }

    pub fn reads_all(self) -> bool {
        matches!(self, Account::Offline | Account::Online)
    }
}

/// `<state dir>/sandbox`.
pub fn sandbox_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("sandbox")
}

/// `<state dir>/sandbox/setup.json`, written last by the setup.
pub fn setup_file(state_dir: &Path) -> PathBuf {
    sandbox_dir(state_dir).join("setup.json")
}

/// `<state dir>/sandbox-temp/<account>`: the account's temporary folder, which only it of the
/// sandbox accounts may write; each elevated run makes its `TEMP` in it.
pub fn temp_dir(state_dir: &Path, account: Account) -> PathBuf {
    state_dir.join("sandbox-temp").join(account.arg())
}

/// The registry key whose `DWORD` 0 values hide accounts from the sign-in screen.
pub const HIDDEN_USERS_KEY: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\SpecialAccounts\UserList";

/// `<state dir>/sandbox/users.json`: the accounts and their DPAPI-protected passwords.
pub fn users_file(state_dir: &Path) -> PathBuf {
    sandbox_dir(state_dir).join("users.json")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct SetupMarker {
    version: u32,
    offline_username: String,
    online_username: String,
    limited_offline_username: String,
    limited_online_username: String,
    created_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct UserRecord {
    username: String,
    /// The DPAPI-protected password, base64.
    password: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct UsersFile {
    version: u32,
    offline: UserRecord,
    online: UserRecord,
    limited_offline: UserRecord,
    limited_online: UserRecord,
}

impl UsersFile {
    fn record(&self, account: Account) -> &UserRecord {
        match account {
            Account::Offline => &self.offline,
            Account::Online => &self.online,
            Account::LimitedOffline => &self.limited_offline,
            Account::LimitedOnline => &self.limited_online,
        }
    }
}

/// The reason a request that needs the elevated backend is refused on a node that is not set
/// up: what is missing and the command, with the node's state directory.
pub fn not_set_up(state_dir: Option<&Path>, missing: &str) -> String {
    match state_dir {
        Some(dir) => format!(
            "it is not set up on this node ({missing}). An administrator runs \"{} --state-dir {}\" once",
            super::plan::SETUP_COMMAND,
            super::quote_arg(&dir.to_string_lossy())
        ),
        None => format!("it is not set up on this node ({missing}). An administrator runs \"{}\" once", super::plan::SETUP_COMMAND),
    }
}

/// Whether the node's setup is done: `Ok` when it is, else what is missing (SPEC `FR-X9l`
/// detection).
pub fn status(state_dir: &Path) -> Result<(), String> {
    check(state_dir, &|name| account_sid(name).is_ok(), &|blob| {
        dpapi(blob, false).is_ok()
    })
}

/// [`status`] with the account lookup and the DPAPI decryption given: both files parse, carry
/// [`SETUP_VERSION`], name the same accounts, every account resolves and every password
/// decrypts. The first check that fails is the answer.
pub fn check(
    state_dir: &Path,
    resolves: &dyn Fn(&str) -> bool,
    decrypts: &dyn Fn(&[u8]) -> bool,
) -> Result<(), String> {
    let marker_path = setup_file(state_dir);
    let users_path = users_file(state_dir);
    let marker: SetupMarker = read_json(&marker_path)?;
    let users: UsersFile = read_json(&users_path)?;
    for (path, version) in [(&marker_path, marker.version), (&users_path, users.version)] {
        if version != SETUP_VERSION {
            return Err(format!(
                "{} is from setup version {version} and this node needs version {SETUP_VERSION}",
                path.display()
            ));
        }
    }
    let named = [
        (&marker.offline_username, &users.offline.username),
        (&marker.online_username, &users.online.username),
        (
            &marker.limited_offline_username,
            &users.limited_offline.username,
        ),
        (
            &marker.limited_online_username,
            &users.limited_online.username,
        ),
    ];
    for (account, (in_marker, in_users)) in Account::ALL.into_iter().zip(named) {
        if in_marker != in_users || in_marker != account.username() {
            return Err(format!(
                "{} names {in_marker} and {} names {in_users} where this node uses {}",
                marker_path.display(),
                users_path.display(),
                account.username()
            ));
        }
    }
    for account in Account::ALL {
        if !resolves(account.username()) {
            return Err(format!("the account {} does not exist", account.username()));
        }
    }
    for account in Account::ALL {
        let decrypted = base64::engine::general_purpose::STANDARD
            .decode(&users.record(account).password)
            .map(|blob| decrypts(&blob));
        if !matches!(decrypted, Ok(true)) {
            return Err(format!(
                "the password of {} in {} does not decrypt for this account",
                account.username(),
                users_path.display()
            ));
        }
    }
    Ok(())
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T, String> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(format!("{} does not exist", path.display()))
        }
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    };
    serde_json::from_slice(&bytes).map_err(|e| {
        format!(
            "{} is not a setup file this node reads: {e}",
            path.display()
        )
    })
}

/// The password of `account`, unprotected with DPAPI for the node's own account.
pub fn password(state_dir: &Path, account: Account) -> io::Result<String> {
    let path = users_file(state_dir);
    let users: UsersFile = read_json(&path).map_err(io::Error::other)?;
    let blob = base64::engine::general_purpose::STANDARD
        .decode(&users.record(account).password)
        .map_err(|e| {
            io::Error::other(format!(
                "{}: the password of {} is not base64: {e}",
                path.display(),
                account.username()
            ))
        })?;
    let plain = dpapi(&blob, false)?;
    String::from_utf8(plain).map_err(|e| {
        io::Error::other(format!(
            "the password of {} is not UTF-8: {e}",
            account.username()
        ))
    })
}

/// `ember-node sandbox setup`: provisions the elevated backend for the node whose state
/// directory is `state_dir` and answers what it did, one line each. Refuses without
/// administrator rights, changing nothing.
pub fn run(state_dir: &Path) -> Result<Vec<String>, String> {
    match is_admin() {
        Ok(true) => {}
        Ok(false) => {
            return Err(format!(
                "{} needs administrator rights: run it from an elevated terminal of the account the node runs as",
                super::plan::SETUP_COMMAND
            ))
        }
        Err(e) => return Err(format!("cannot tell whether this terminal has administrator rights: {e}")),
    }
    let mut report = Vec::new();
    let dir = sandbox_dir(state_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    // A setup that fails half way leaves no marker, so the node keeps refusing (codex-rs
    // `prepare_setup_marker`).
    let marker_path = setup_file(state_dir);
    match std::fs::remove_file(&marker_path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot remove {}: {e}", marker_path.display())),
    }

    for group in [USERS_GROUP, READERS_GROUP] {
        ensure_group(group).map_err(|e| format!("cannot make the local group {group}: {e}"))?;
        report.push(format!("local group {group}"));
    }
    allow_local_logon(USERS_GROUP)
        .map_err(|e| format!("cannot let {USERS_GROUP} log on locally: {e}"))?;
    report.push(format!("{USERS_GROUP} may log on locally"));
    let users_group = account_name_of_sid(BUILTIN_USERS)
        .map_err(|e| format!("cannot find the Users group: {e}"))?;
    let mut records = Vec::new();
    for account in Account::ALL {
        let name = account.username();
        let secret =
            random_password().map_err(|e| format!("cannot make a password for {name}: {e}"))?;
        ensure_user(name, &secret)
            .map_err(|e| format!("cannot make the local account {name}: {e}"))?;
        // NetUserAdd puts every new account in Users. Only the accounts that read everything
        // stay there: a limited account reads only what its run grants it.
        let groups = if account.reads_all() {
            vec![USERS_GROUP, users_group.as_str(), READERS_GROUP]
        } else {
            vec![USERS_GROUP]
        };
        for group in groups {
            add_member(group, name).map_err(|e| format!("cannot add {name} to {group}: {e}"))?;
        }
        if !account.reads_all() {
            remove_member(&users_group, name)
                .map_err(|e| format!("cannot remove {name} from {users_group}: {e}"))?;
        }
        let protected = dpapi(secret.as_bytes(), true)
            .map_err(|e| format!("cannot protect the password of {name}: {e}"))?;
        records.push(UserRecord {
            username: name.to_string(),
            password: base64::engine::general_purpose::STANDARD.encode(protected),
        });
        report.push(format!("local account {name}"));
    }
    let names = Account::ALL.map(Account::username);
    hide_users(&names)
        .map_err(|e| format!("cannot hide the sandbox accounts from the sign-in screen: {e}"))?;
    report.push(format!(
        "{} hidden from the sign-in screen",
        names.join(", ")
    ));
    for account in Account::ALL {
        let dir = temp_dir(state_dir, account);
        std::fs::create_dir_all(&dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
        let sid = account_sid(account.username())
            .and_then(|sid| LocalSid::from_string(&sid))
            .map_err(|e| format!("cannot find {}: {e}", account.username()))?;
        acl::allow_write(&dir, sid.as_ptr()).map_err(|e| {
            format!(
                "cannot let {} write {}: {e}",
                account.username(),
                dir.display()
            )
        })?;
        report.push(format!("temporary folder {}", dir.display()));
    }
    let mut records = records.into_iter();
    let mut next = || records.next().expect("one record per account");
    let users = UsersFile {
        version: SETUP_VERSION,
        offline: next(),
        online: next(),
        limited_offline: next(),
        limited_online: next(),
    };
    write_json(&users_file(state_dir), &users)?;
    report.push(format!("passwords in {}", users_file(state_dir).display()));

    let offline = [
        Account::Offline.username(),
        Account::LimitedOffline.username(),
    ];
    let count =
        wfp::install(&offline).map_err(|e| format!("cannot install the network filters: {e}"))?;
    report.push(format!(
        "{count} WFP block filters for {}",
        offline.join(" and ")
    ));

    let created_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let marker = SetupMarker {
        version: SETUP_VERSION,
        offline_username: Account::Offline.username().into(),
        online_username: Account::Online.username().into(),
        limited_offline_username: Account::LimitedOffline.username().into(),
        limited_online_username: Account::LimitedOnline.username().into(),
        created_at,
    };
    write_json(&marker_path, &marker)?;
    report.push(format!("setup recorded in {}", marker_path.display()));
    Ok(report)
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<(), String> {
    let text = serde_json::to_vec_pretty(value)
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    let partial = path.with_extension("partial");
    std::fs::write(&partial, text)
        .map_err(|e| format!("cannot write {}: {e}", partial.display()))?;
    std::fs::rename(&partial, path).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// Hides `names` from the sign-in screen: a `DWORD` 0 value per name under [`HIDDEN_USERS_KEY`]
/// in `HKEY_LOCAL_MACHINE` (codex-rs `hide_users_in_winlogon`).
fn hide_users(names: &[&str]) -> io::Result<()> {
    let path = wide(HIDDEN_USERS_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: a NUL-terminated key path and an out key, closed below.
    let status = unsafe {
        RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            path.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let mut result = Ok(());
    for name in names {
        let value: u32 = 0;
        let name_w = wide(name);
        // SAFETY: an open key, a NUL-terminated value name and four bytes of data.
        let status = unsafe {
            RegSetValueExW(
                key,
                name_w.as_ptr(),
                0,
                REG_DWORD,
                (&value as *const u32).cast(),
                std::mem::size_of::<u32>() as u32,
            )
        };
        if status != ERROR_SUCCESS {
            result = Err(io::Error::other(format!(
                "{name}: {}",
                io::Error::from_raw_os_error(status as i32)
            )));
            break;
        }
    }
    // SAFETY: the key opened above.
    unsafe { RegCloseKey(key) };
    result
}

/// This process runs with the Administrators group enabled (codex-rs `is_elevated`).
fn is_admin() -> io::Result<bool> {
    let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut size = SECURITY_MAX_SID_SIZE;
    // SAFETY: a buffer of the maximum SID size.
    if unsafe {
        CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            std::ptr::null_mut(),
            sid.as_mut_ptr().cast(),
            &mut size,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut member = 0;
    // SAFETY: the calling thread's token, the SID above and an out flag.
    if unsafe { CheckTokenMembership(std::ptr::null_mut(), sid.as_mut_ptr().cast(), &mut member) }
        == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(member != 0)
}

fn net(code: u32, what: &str) -> io::Result<()> {
    if code == NERR_Success {
        Ok(())
    } else {
        Err(io::Error::other(format!("{what} failed: error {code}")))
    }
}

fn ensure_group(name: &str) -> io::Result<()> {
    let name_w = wide(name);
    let comment = wide("Ember sandbox accounts");
    let info = LOCALGROUP_INFO_1 {
        lgrpi1_name: name_w.as_ptr() as *mut u16,
        lgrpi1_comment: comment.as_ptr() as *mut u16,
    };
    // SAFETY: level 1 group information whose strings outlive the call.
    let code = unsafe {
        NetLocalGroupAdd(
            std::ptr::null(),
            1,
            (&info as *const LOCALGROUP_INFO_1).cast(),
            std::ptr::null_mut(),
        )
    };
    if code == NERR_GroupExists || code == ERROR_ALIAS_EXISTS {
        return Ok(());
    }
    net(code, "NetLocalGroupAdd")
}

/// Creates the account with `secret`; an account left by an earlier setup is deleted and made
/// again. Resetting its password instead (codex-rs `ensure_local_user`, `NetUserSetInfo` level
/// 1003) is held to the machine's password history and minimum age, so a second setup on the
/// same day failed with `NERR_PasswordTooShort` (2245, CI run 47261659599) although a new
/// account takes the same password. The new account has a new SID; the setup grants its
/// temporary folders and network filters to the SID it finds afterwards.
fn ensure_user(name: &str, secret: &str) -> io::Result<()> {
    let name_w = wide(name);
    let secret_w = wide(secret);
    let info = USER_INFO_1 {
        usri1_name: name_w.as_ptr() as *mut u16,
        usri1_password: secret_w.as_ptr() as *mut u16,
        usri1_priv: USER_PRIV_USER,
        usri1_flags: UF_SCRIPT | UF_DONT_EXPIRE_PASSWD,
        ..Default::default()
    };
    // SAFETY: level 1 user information whose strings outlive the call.
    let add = || unsafe {
        NetUserAdd(
            std::ptr::null(),
            1,
            (&info as *const USER_INFO_1).cast(),
            std::ptr::null_mut(),
        )
    };
    let added = add();
    if added != NERR_UserExists {
        return net(added, "NetUserAdd");
    }
    // SAFETY: a NUL-terminated account name.
    net(
        unsafe { NetUserDel(std::ptr::null(), name_w.as_ptr()) },
        "NetUserDel of the earlier account",
    )?;
    net(add(), "NetUserAdd after deleting the earlier account")
}

fn add_member(group: &str, member: &str) -> io::Result<()> {
    let group_w = wide(group);
    let member_w = wide(member);
    let info = LOCALGROUP_MEMBERS_INFO_3 {
        lgrmi3_domainandname: member_w.as_ptr() as *mut u16,
    };
    // SAFETY: one level 3 member whose string outlives the call.
    let code = unsafe {
        NetLocalGroupAddMembers(
            std::ptr::null(),
            group_w.as_ptr(),
            3,
            (&info as *const LOCALGROUP_MEMBERS_INFO_3).cast(),
            1,
        )
    };
    if code == ERROR_MEMBER_IN_ALIAS {
        return Ok(());
    }
    net(code, "NetLocalGroupAddMembers")
}

fn remove_member(group: &str, member: &str) -> io::Result<()> {
    let group_w = wide(group);
    let member_w = wide(member);
    let info = LOCALGROUP_MEMBERS_INFO_3 {
        lgrmi3_domainandname: member_w.as_ptr() as *mut u16,
    };
    // SAFETY: one level 3 member whose string outlives the call.
    let code = unsafe {
        NetLocalGroupDelMembers(
            std::ptr::null(),
            group_w.as_ptr(),
            3,
            (&info as *const LOCALGROUP_MEMBERS_INFO_3).cast(),
            1,
        )
    };
    if code == ERROR_MEMBER_NOT_IN_ALIAS {
        return Ok(());
    }
    net(code, "NetLocalGroupDelMembers")
}

/// Grants the local group `group` "Allow log on locally" (`SeInteractiveLogonRight`), which
/// `CreateProcessWithLogonW` needs and which the limited accounts no longer get through `Users`.
fn allow_local_logon(group: &str) -> io::Result<()> {
    let sid = LocalSid::from_string(&account_sid(group)?)?;
    let attributes = LSA_OBJECT_ATTRIBUTES {
        Length: std::mem::size_of::<LSA_OBJECT_ATTRIBUTES>() as u32,
        ..Default::default()
    };
    let mut policy: LSA_HANDLE = 0;
    // SAFETY: the local policy, zeroed attributes and an out handle.
    let status = unsafe {
        LsaOpenPolicy(
            std::ptr::null(),
            &attributes,
            (POLICY_CREATE_ACCOUNT | POLICY_LOOKUP_NAMES) as u32,
            &mut policy,
        )
    };
    if status != 0 {
        // SAFETY: converts an NTSTATUS.
        return Err(io::Error::from_raw_os_error(
            unsafe { LsaNtStatusToWinError(status) } as i32,
        ));
    }
    let mut right = wide("SeInteractiveLogonRight");
    let bytes = ((right.len() - 1) * 2) as u16;
    let name = LSA_UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes + 2,
        Buffer: right.as_mut_ptr(),
    };
    // SAFETY: the open policy, the group's SID and one right whose buffer outlives the call.
    let status = unsafe { LsaAddAccountRights(policy, sid.as_ptr(), &name, 1) };
    // SAFETY: the handle LsaOpenPolicy returned.
    unsafe { LsaClose(policy) };
    if status != 0 {
        // SAFETY: converts an NTSTATUS.
        return Err(io::Error::from_raw_os_error(
            unsafe { LsaNtStatusToWinError(status) } as i32,
        ));
    }
    Ok(())
}

/// 24 characters from the system's preferred RNG (codex-rs `random_password` draws them the
/// same way from its RNG).
fn random_password() -> io::Result<String> {
    const CHARS: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*()-_=+";
    let mut bytes = [0u8; 24];
    // SAFETY: the system RNG filling a buffer of the given length.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(io::Error::other(format!(
            "BCryptGenRandom failed: 0x{status:08X}"
        )));
    }
    Ok(bytes
        .iter()
        .map(|b| CHARS[*b as usize % CHARS.len()] as char)
        .collect())
}

/// DPAPI for the current account: protects (`protect`) or unprotects `data`.
fn dpapi(data: &[u8], protect: bool) -> io::Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    // SAFETY: an input blob over `data` and an output blob DPAPI allocates.
    let ok = unsafe {
        if protect {
            CryptProtectData(
                &input,
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                std::ptr::null_mut(),
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        }
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: DPAPI returned `cbData` bytes at `pbData`, freed here with LocalFree.
    let out = unsafe { std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec() };
    unsafe { LocalFree(output.pbData as HLOCAL) };
    Ok(out)
}

/// The string SID of a local account or group.
pub fn account_sid(name: &str) -> io::Result<String> {
    let name_w = wide(name);
    let mut sid_len = 0u32;
    let mut domain_len = 0u32;
    let mut use_type: SID_NAME_USE = 0;
    // SAFETY: a size query with null buffers.
    unsafe {
        LookupAccountNameW(
            std::ptr::null(),
            name_w.as_ptr(),
            std::ptr::null_mut(),
            &mut sid_len,
            std::ptr::null_mut(),
            &mut domain_len,
            &mut use_type,
        )
    };
    if sid_len == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut sid = vec![0u8; sid_len as usize];
    let mut domain = vec![0u16; domain_len.max(1) as usize];
    // SAFETY: buffers of the sizes the query answered.
    if unsafe {
        LookupAccountNameW(
            std::ptr::null(),
            name_w.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut sid_len,
            domain.as_mut_ptr(),
            &mut domain_len,
            &mut use_type,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    sid_string(sid.as_mut_ptr().cast())
}

/// The string form of the SID at `sid`.
pub fn sid_string(sid: *mut c_void) -> io::Result<String> {
    let mut text: *mut u16 = std::ptr::null_mut();
    // SAFETY: a valid SID and an out pointer LocalAlloc'd by the call.
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a NUL-terminated string the call allocated, freed here.
    let out = unsafe {
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text as HLOCAL);
        s
    };
    Ok(out)
}

/// The name of the account or group with the string SID `sid` (codex-rs
/// `lookup_account_name_for_sid`).
fn account_name_of_sid(sid: &str) -> io::Result<String> {
    let mut psid: *mut c_void = std::ptr::null_mut();
    // SAFETY: a NUL-terminated string and an out pointer, freed below.
    if unsafe { ConvertStringSidToSidW(wide(sid).as_ptr(), &mut psid) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let result = (|| {
        let (mut name_len, mut domain_len, mut use_type) = (0u32, 0u32, 0 as SID_NAME_USE);
        // SAFETY: a size query.
        let ok = unsafe {
            LookupAccountSidW(
                std::ptr::null(),
                psid,
                std::ptr::null_mut(),
                &mut name_len,
                std::ptr::null_mut(),
                &mut domain_len,
                &mut use_type,
            )
        };
        if ok == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
                return Err(error);
            }
        }
        let mut name = vec![0u16; name_len as usize];
        let mut domain = vec![0u16; domain_len.max(1) as usize];
        // SAFETY: buffers of the sizes the query answered.
        if unsafe {
            LookupAccountSidW(
                std::ptr::null(),
                psid,
                name.as_mut_ptr(),
                &mut name_len,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut use_type,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(String::from_utf16_lossy(&name[..name_len as usize]))
    })();
    // SAFETY: allocated by ConvertStringSidToSidW.
    unsafe { LocalFree(psid as HLOCAL) };
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch() -> tempfile::TempDir {
        let base =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.scratch/platform-sandbox-windows");
        std::fs::create_dir_all(&base).unwrap();
        tempfile::tempdir_in(&base).unwrap()
    }

    fn record(account: Account) -> UserRecord {
        UserRecord {
            username: account.username().into(),
            password: "AAAA".into(),
        }
    }

    fn write_setup(state: &Path, version: u32, offline: &str) {
        std::fs::create_dir_all(sandbox_dir(state)).unwrap();
        let marker = SetupMarker {
            version,
            offline_username: offline.into(),
            online_username: Account::Online.username().into(),
            limited_offline_username: Account::LimitedOffline.username().into(),
            limited_online_username: Account::LimitedOnline.username().into(),
            created_at: 1,
        };
        std::fs::write(setup_file(state), serde_json::to_vec(&marker).unwrap()).unwrap();
        let users = UsersFile {
            version,
            offline: UserRecord {
                username: offline.into(),
                password: "AAAA".into(),
            },
            online: record(Account::Online),
            limited_offline: record(Account::LimitedOffline),
            limited_online: record(Account::LimitedOnline),
        };
        std::fs::write(users_file(state), serde_json::to_vec(&users).unwrap()).unwrap();
    }

    const EVERY_ACCOUNT: &dyn Fn(&str) -> bool = &|_| true;
    const DECRYPTS: &dyn Fn(&[u8]) -> bool = &|_| true;

    #[test]
    fn fr_x9l_windows_setup_is_done_when_both_files_match_the_version_and_the_accounts_exist() {
        let dir = scratch();
        let state = dir.path();
        write_setup(state, SETUP_VERSION, Account::Offline.username());
        assert_eq!(check(state, EVERY_ACCOUNT, DECRYPTS), Ok(()));
        assert!(setup_file(state).starts_with(state) && users_file(state).starts_with(state));
        assert_eq!(
            temp_dir(state, Account::LimitedOnline),
            state.join("sandbox-temp").join("limited-online")
        );
    }

    #[test]
    fn fr_x9l_windows_setup_detection_names_the_first_missing_part() {
        let dir = scratch();
        let state = dir.path();
        let missing = check(state, EVERY_ACCOUNT, DECRYPTS).unwrap_err();
        assert!(missing.contains("setup.json does not exist"), "{missing}");

        write_setup(state, SETUP_VERSION, Account::Offline.username());
        std::fs::remove_file(users_file(state)).unwrap();
        let missing = check(state, EVERY_ACCOUNT, DECRYPTS).unwrap_err();
        assert!(missing.contains("users.json does not exist"), "{missing}");

        write_setup(state, SETUP_VERSION - 1, Account::Offline.username());
        let older = check(state, EVERY_ACCOUNT, DECRYPTS).unwrap_err();
        assert!(
            older.contains(&format!("setup version {}", SETUP_VERSION - 1))
                && older.contains("needs version"),
            "{older}"
        );

        write_setup(state, SETUP_VERSION, "SomeoneElse");
        let other = check(state, EVERY_ACCOUNT, DECRYPTS).unwrap_err();
        assert!(other.contains("SomeoneElse"), "{other}");

        write_setup(state, SETUP_VERSION, Account::Offline.username());
        let gone = check(
            state,
            &|name| name != Account::LimitedOnline.username(),
            DECRYPTS,
        )
        .unwrap_err();
        assert_eq!(gone, "the account EmberLimitedOnline does not exist");

        write_setup(state, SETUP_VERSION, Account::Offline.username());
        let undecryptable = check(state, EVERY_ACCOUNT, &|_| false).unwrap_err();
        assert!(
            undecryptable.contains("password of EmberSandboxOffline")
                && undecryptable.contains("does not decrypt"),
            "{undecryptable}"
        );

        let mut users: UsersFile =
            serde_json::from_slice(&std::fs::read(users_file(state)).unwrap()).unwrap();
        users.online.password = "not base64!".into();
        std::fs::write(users_file(state), serde_json::to_vec(&users).unwrap()).unwrap();
        let garbled = check(state, EVERY_ACCOUNT, DECRYPTS).unwrap_err();
        assert!(
            garbled.contains("password of EmberSandboxOnline")
                && garbled.contains("does not decrypt"),
            "{garbled}"
        );

        std::fs::write(setup_file(state), "not json").unwrap();
        assert!(check(state, EVERY_ACCOUNT, DECRYPTS)
            .unwrap_err()
            .contains("is not a setup file"));
    }

    #[test]
    fn fr_x9l_windows_setup_status_of_a_fresh_state_dir_is_not_set_up() {
        let dir = scratch();
        let reason = status(dir.path()).unwrap_err();
        assert!(reason.contains("does not exist"), "{reason}");
        let text = not_set_up(Some(dir.path()), &reason);
        assert!(
            text.contains("ember-node sandbox setup --state-dir"),
            "{text}"
        );
    }

    #[test]
    fn fr_x9l_windows_each_run_uses_the_account_of_its_network_and_reads() {
        assert_eq!(Account::for_run(false, true), Account::Offline);
        assert_eq!(Account::for_run(true, true), Account::Online);
        assert_eq!(Account::for_run(false, false), Account::LimitedOffline);
        assert_eq!(Account::for_run(true, false), Account::LimitedOnline);
        for account in Account::ALL {
            assert!(account.username().len() <= 20, "{}", account.username());
            assert_eq!(Account::from_arg(account.arg()), Some(account));
            assert_eq!(
                account.network(),
                matches!(account, Account::Online | Account::LimitedOnline)
            );
        }
    }
}
