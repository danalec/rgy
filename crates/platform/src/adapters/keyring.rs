// SPDX-License-Identifier: AGPL-3.0-only

//! The operating system's own keyring.
//!
//! The design's §14.1 says the per-user key comes from the operating
//! system — DPAPI on Windows, the Keychain on macOS, `secret-service` or
//! `keyctl` on Linux — and that the key is **never plaintext on disk**.
//!
//! This is the Windows half: **DPAPI** (the Data Protection API), which
//! ties a secret to the user's login. The bytes are encrypted by the
//! operating system under the user's own credentials, so the file on disk
//! is useless to anybody else and useless to the reader after a password
//! change — which is the point: the index's key belongs to the person, not
//! to the machine.
//!
//! Two things this does that a hand-rolled scheme would not:
//!
//! * **It never prompts.** `CRYPTPROTECT_UI_FORBIDDEN` says so, and the
//!   design's promise is "never elevated, never asks". A keyring that
//!   opened a dialog would break that promise in the middle of a login.
//! * **It is the platform's own.** The key's protection, its rotation and
//!   its lifetime are the operating system's business, and the operating
//!   system has been doing it for longer than this product.
//!
//! **And this is the Linux half: the kernel's own keyring** (`keyctl`),
//! which is the route the design names for Linux and the one that can be
//! TESTED on the machine that ships it. The secret goes into the
//! kernel, under the user's own keyring, and what is written to disk is
//! the key's id — four bytes that mean nothing outside the kernel and
//! nothing at all without the key.
//!
//! **The permissions are set by hand**, because the kernel's default is
//! not enough for a key another process has to open: MEASURED on the
//! CachyOS box on 2026-11-11, a key added with the default came back
//! with the permission word `3f010000` — the possessor's bits and the
//! user's view only — so the creating process could read it and
//! no other process could. The daemon is another process, so the key is
//! given the user's own bits (`3f3f0000`) and the group's and the others'
//! bits are left empty. Only a process that POSSESSES a key may set
//! them, so the key is born in the session's keyring and linked into the
//! user's; the Linux module says what that costs and what it buys.
//!
//! **On Linux the user has ONE key, and it is not forever.** The kernel
//! keeps one key of the product's per user, under one description, so
//! every index the user seals names the same key: a second `key init`
//! that minted a new secret over it took the key from under the first
//! index. And the kernel's keyring is memory — a reboot empties it — so
//! a sealed index outlives its key. The Linux module says both, with the
//! measurements, and [`held`] and [`gone`] are what the key store asks.
//!
//! macOS has no keyring here: the Keychain is Objective-C, and a binding
//! that cannot be TESTED on the machine that ships it is a source of
//! wrong answers rather than of no answers. So the passphrase route
//! stands there, and it is the documented fallback.

/// Whether this machine has a keyring the product can use.
pub fn has_a_keyring() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(target_os = "linux")]
    {
        true
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        false
    }
}

/// The name of the keyring, for the reader who asks.
pub fn keyring_name() -> &'static str {
    #[cfg(windows)]
    {
        "DPAPI (the user's own login)"
    }
    #[cfg(target_os = "linux")]
    {
        "the kernel's keyring (the user's own)"
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        "none (the passphrase route)"
    }
}

/// Protect a secret with the operating system.
///
/// The answer is the blob the platform produced, and it is opaque: it is
/// the platform's format and the platform's business.
#[cfg(windows)]
pub fn protect(secret: &[u8]) -> Result<Vec<u8>, String> {
    dpapi::protect(secret)
}

/// Unprotect a blob the operating system produced.
#[cfg(windows)]
pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
    dpapi::unprotect(blob)
}

/// Protect a secret with the operating system.
///
/// There is no keyring here, so this refuses. The caller falls back to the
/// passphrase route, and says so.
#[cfg(not(any(windows, target_os = "linux")))]
pub fn protect(_secret: &[u8]) -> Result<Vec<u8>, String> {
    Err(String::from(
        "this machine has no keyring the product can use",
    ))
}

/// Unprotect a blob the operating system produced.
///
/// There is no keyring here, so this refuses.
#[cfg(not(any(windows, target_os = "linux")))]
pub fn unprotect(_blob: &[u8]) -> Result<Vec<u8>, String> {
    Err(String::from(
        "this machine has no keyring the product can use",
    ))
}

/// The Linux half: the kernel's own keyring.
///
/// The design's §14.1 names "`secret-service` or `keyctl` on Linux", and
/// this is the `keyctl` one: the secret goes into the KERNEL's keyring,
/// and what is written to disk is the key's id and nothing else. The
/// secret itself never leaves the kernel and never touches the disk —
/// which is the whole point of the route, and the reason the passphrase
/// route is the fallback rather than the rule.
///
/// The key's HOME is the user's keyring (`_uid.<uid>`): every process of
/// the user finds it there, and it outlives the login that wrote it. An
/// index whose key died with the session is an index nobody can open.
///
/// The key's CRADLE is the session's keyring, and the key stays linked
/// there as well as in its home — for a reason the kernel keeps and a
/// desktop login hides: **only a process that POSSESSES a key may set the
/// key's permissions**, and a process possesses the keys its own thread,
/// process and session keyrings reach. A login session reaches the user's
/// keyring through the session's, so a key added straight into the user's
/// keyring was possessed by the process that made it, and setting its
/// permissions right there worked on every machine the owner has.
/// MEASURED on the hosted Ubuntu runners on 2026-12-07 (x86_64 and arm64
/// alike): a job runs with a session keyring of its own that does not
/// reach the user's keyring, so the process does not possess the key it
/// has just made there — the key comes up with `3f010000`, whose user
/// class is the view alone (`alswrv-----v------------`) — and the setperm
/// is refused with EACCES. In the session's keyring the key is possessed
/// by the very processes that made it, on every machine and whatever the
/// session looks like, and the home in the user's keyring is what
/// outlives the session.
///
/// The cradle is also where the processes of one session agree on one
/// key: `add_key` into a keyring that already holds a key of the same
/// type and description replaces that key's payload and answers with its
/// id, so two processes that make the key at the same instant converge
/// on one id. MEASURED on the hosted runners on 2026-12-07: a second key
/// linked into the user's keyring under the same description displaces
/// the first, which loses its last link and is gone — and an index whose
/// key file named that id is an index nobody can open. A cradle each
/// process kept to itself (the thread's keyring) would displace exactly
/// that way, every time two processes raced.
///
/// **The cradle can be taken away while the process lives.** The session's
/// keyring belongs to the login that made it, and a login's end can
/// revoke it: Arch's `system-login` — which `system-remote-login` and so
/// every ssh login includes — runs `pam_keyinit.so force revoke`, so a
/// process that outlives its login goes on holding a keyring the kernel
/// refuses. MEASURED on the CachyOS box on 2026-12-25: a command left
/// detached by an ssh session that then closed found its own session
/// keyring empty and `add_key` into it answered `EKEYREVOKED` (128) —
/// the suite's own red, the first time the gate ran that way — and the
/// first `key init` of such a process failed with it. The session's
/// keyring is the kernel's and the login's, not the product's: when it
/// is revoked or expired the calling thread joins a session keyring of
/// its own and the key is born there. Nothing else is lost, because a
/// revoked keyring held nothing anybody could reach.
///
/// **The user has ONE key, and every index of the user names it.** The
/// description is the product's and not the index's, so the kernel holds
/// one key under it per user, and `add_key` replaces the payload of the
/// key a keyring already holds. A `key init` that minted a fresh secret
/// therefore took the key from under every index the user had already
/// sealed. MEASURED on the CachyOS box on 2026-12-25: index A was
/// sealed, synced and answering; `key init` of index B, under another
/// index root, answered 0; A's query then answered `the sealed bytes did
/// not verify`. So the key store NAMES the key the kernel already holds
/// ([`held`]) and mints a secret only where there is none to name.
///
/// **The key is memory, and a reboot empties the kernel.** `keyrings(7)`:
/// a "user" key "is kept entirely within kernel memory". The id the key
/// file carries names a key that is gone after the next boot, and the
/// sealed segments with it — nobody can open them again, by anything.
/// [`gone`] says when that is what happened, so the reader is told what
/// became of its key and the way back (`rgy key init` and `rgy sync`,
/// which builds the index again), and not `Required key not available`.
#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::{c_char, c_long, c_void};

    /// `add_key`'s syscall number, which is the architecture's.
    ///
    /// MEASURED on 2026-11-11 on the CachyOS box (x86_64) with the
    /// `libc` crate's table, and read from the box's own
    /// `asm-generic/unistd.h` for the architectures that use it: 248 on
    /// x86_64 (and on the 32-bit x86 and arm, whose tables agree), 217
    /// on the generic ones.
    #[cfg(any(target_arch = "x86_64", target_arch = "x86", target_arch = "arm"))]
    const SYS_ADD_KEY: c_long = 248;
    #[cfg(any(
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64",
        target_arch = "s390x",
        target_arch = "powerpc64",
        target_arch = "mips64"
    ))]
    const SYS_ADD_KEY: c_long = 217;

    /// `keyctl`'s syscall number, which is the architecture's.
    ///
    /// MEASURED on the same day, the same way: 250 on x86_64 (and the
    /// 32-bit x86 and arm), 219 on the generic ones.
    #[cfg(any(target_arch = "x86_64", target_arch = "x86", target_arch = "arm"))]
    const SYS_KEYCTL: c_long = 250;
    #[cfg(any(
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64",
        target_arch = "s390x",
        target_arch = "powerpc64",
        target_arch = "mips64"
    ))]
    const SYS_KEYCTL: c_long = 219;

    /// The syscall number is the architecture's, and the tree builds for
    /// the ones above.
    #[cfg(not(any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "arm",
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "loongarch64",
        target_arch = "s390x",
        target_arch = "powerpc64",
        target_arch = "mips64"
    )))]
    compile_error!("the keyring's syscall numbers are declared for the 64-bit Linux architectures");

    /// The keyctl's operations.
    ///
    /// The numbers are the kernel's own (`linux/keyctl.h`, read on the
    /// CachyOS box on 2026-11-11, and again on 2026-12-07 from the copy
    /// the `zig` toolchain ships, which is the one UAPI header this
    /// Windows machine holds): the update replaces a key's payload, the
    /// setperm says who may, the describe says who may, the link and the
    /// unlink move a key between two keyrings, the search finds a key by
    /// its description, and the read takes a key's payload out. The join
    /// gives the calling thread a session keyring of its own, and the
    /// revoke takes a key's — both read from the box's own header again
    /// on 2026-12-25.
    pub const KEYCTL_JOIN_SESSION_KEYRING: c_long = 1;
    pub const KEYCTL_UPDATE: c_long = 2;
    pub const KEYCTL_SETPERM: c_long = 5;
    pub const KEYCTL_DESCRIBE: c_long = 6;
    pub const KEYCTL_LINK: c_long = 8;
    pub const KEYCTL_UNLINK: c_long = 9;
    pub const KEYCTL_SEARCH: c_long = 10;
    pub const KEYCTL_READ: c_long = 11;

    /// The tests set their own stage with these two.
    #[cfg(test)]
    pub const KEYCTL_GET_KEYRING_ID: c_long = 0;
    #[cfg(test)]
    pub const KEYCTL_REVOKE: c_long = 3;

    /// The kernel's three answers about a key that is not there to be
    /// used: no key carries the id, the key's time came, the key was
    /// revoked.
    ///
    /// MEASURED on the CachyOS box on 2026-12-25, from the box's own
    /// `asm-generic/errno.h`: 126, 127 and 128.
    const ENOKEY: i32 = 126;
    const EKEYEXPIRED: i32 = 127;
    const EKEYREVOKED: i32 = 128;

    /// The user keyring: the keyring that belongs to the user and lives
    /// as long as the user's own session does. The key's HOME.
    pub const KEY_SPEC_USER_KEYRING: i32 = -4;

    /// The session keyring: the keyring the processes of one session
    /// share, and the one whose keys they possess. The key's CRADLE.
    pub const KEY_SPEC_SESSION_KEYRING: i32 = -3;

    /// The thread keyring, which belongs to one thread alone: a key
    /// left there dies with the thread, and no other process can
    /// converge on it.
    pub const KEY_SPEC_THREAD_KEYRING: i32 = -1;

    #[cfg(test)]
    pub const KEY_SPEC_USER_SESSION_KEYRING: i32 = -5;

    /// The key's type: a "user" key is a blob the user owns.
    pub const KEY_TYPE_USER: &[u8] = b"user\0";

    /// The permission bits the product's key needs.
    ///
    /// The kernel's words: the possessor's, the user's, the group's and
    /// the others'. The key belongs to the USER — every process of the
    /// user must be able to open the index, and the daemon is another
    /// process, in a session of its own — so the user's bits are view,
    /// read, write, search, link and setattr, and the group's and the
    /// others' get nothing.
    ///
    /// MEASURED on the CachyOS box on 2026-11-11, and on the hosted
    /// runners on 2026-12-07: a key added with the kernel's default came
    /// back as `3f010000`, which is the possessor's bits and the user's
    /// VIEW only — the creating process could read it and no other
    /// process could. The default is not enough for a key that another
    /// process has to open.
    const PERM_USER: u32 = 0x003f_0000;

    /// The possessor's bits: the process that holds the key.
    const PERM_POSSESSOR: u32 = 0x3f00_0000;

    /// The whole word the product's key carries.
    pub const THE_WORD: u32 = PERM_POSSESSOR | PERM_USER;

    unsafe extern "C" {
        /// `syscall` is the C library's own door to the kernel.
        ///
        /// The tree's pattern (see `discovery-linux`'s walk): the number
        /// is the architecture's and the arguments are the kernel's, and
        /// the library does the register shuffling.
        fn syscall(number: c_long, ...) -> c_long;
    }

    /// The kernel's answer: a negative number is an error.
    fn checked(answer: c_long, what: &str) -> Result<c_long, String> {
        if answer < 0 {
            let why = std::io::Error::last_os_error();
            return Err(format!("{what}: {why}"));
        }
        Ok(answer)
    }

    /// The kernel's answer to a call whose whole answer is "done".
    fn done(answer: c_long, what: &str) -> Result<(), String> {
        checked(answer, what).map(|_| ())
    }

    /// The description the key is found by.
    ///
    /// The key's id is what goes on the disk, and the id is found again
    /// through this description: an index that stored only the id could
    /// not find its key again after the kernel had reused the number.
    const DESCRIPTION: &[u8] = b"rgy-index-key\0";

    /// Put the secret into the kernel's keyring, and return the key's id.
    pub fn store(secret: &[u8]) -> Result<i32, String> {
        store_under(DESCRIPTION, secret)
    }

    /// Put the secret into the kernel's keyring under a description, and
    /// return the key's id.
    ///
    /// **The permissions are set after the key exists**, for the same
    /// reason the socket's mode is set after the bind: the key is the
    /// thing being made private, and it only exists once it has been
    /// added. Where it is added is the cradle — see the module's own
    /// words — and from there it is linked into its home.
    ///
    /// A key the user's keyring already holds under this description is
    /// the product's when it carries the product's word, and it is
    /// replaced where it is: its id is what every other process holds,
    /// and a new key would take the ground from under them. A key under
    /// that description with any other word is not the product's — it is
    /// what an earlier version left behind where it could not set the
    /// permissions — and the product's key is made over it.
    ///
    /// A cradle that was revoked or expired is not a refusal: the thread
    /// takes a session keyring of its own and the key is born there (the
    /// module's own words say why that happens, and what was measured).
    pub fn store_under(description: &[u8], secret: &[u8]) -> Result<i32, String> {
        if let Some(id) = ours(description) {
            replace(id, secret)?;
            return Ok(id as i32);
        }

        let id = match born_in_the_cradle(description, secret) {
            Ok(id) => id,
            Err(Unborn::Refused(why)) => return Err(why),
            Err(Unborn::CradleLost) => {
                // The cradle is gone, and it was never the product's to
                // keep: the thread takes one of its own.
                a_cradle_of_its_own()?;
                match born_in_the_cradle(description, secret) {
                    Ok(id) => id,
                    Err(Unborn::Refused(why)) => return Err(why),
                    Err(Unborn::CradleLost) => {
                        return Err(String::from(
                            "the key could not be put in the kernel's keyring: the thread's new \
                             session keyring was revoked under it",
                        ));
                    }
                }
            }
        };
        if let Err(why) = set_perm(id) {
            discard(id);
            return Err(why);
        }
        if let Err(why) = link(id, KEY_SPEC_USER_KEYRING) {
            discard(id);
            return Err(why);
        }
        Ok(id as i32)
    }

    /// Why a key was not born in the cradle.
    enum Unborn {
        /// The cradle itself is gone — revoked, or its time came — and no
        /// key can be born in it.
        CradleLost,
        /// The kernel refused, for a reason another cradle would not change.
        Refused(String),
    }

    /// Put a key in the session's keyring, where the thread possesses it.
    fn born_in_the_cradle(description: &[u8], secret: &[u8]) -> Result<c_long, Unborn> {
        let answer = unsafe {
            syscall(
                SYS_ADD_KEY,
                KEY_TYPE_USER.as_ptr() as *const c_char,
                description.as_ptr() as *const c_char,
                secret.as_ptr() as *const c_void,
                secret.len() as c_long,
                KEY_SPEC_SESSION_KEYRING as c_long,
            )
        };
        if answer >= 0 {
            return Ok(answer);
        }
        // The code is read where the call is, before anything else can set it.
        let why = std::io::Error::last_os_error();
        match why.raw_os_error() {
            Some(EKEYREVOKED) | Some(EKEYEXPIRED) => Err(Unborn::CradleLost),
            _ => Err(Unborn::Refused(format!(
                "the key could not be put in the kernel's keyring: {why}"
            ))),
        }
    }

    /// Give the calling thread a session keyring of its own, and empty.
    ///
    /// `KEYCTL_JOIN_SESSION_KEYRING` with no name: the credential is the
    /// thread's, so the new keyring is the calling thread's alone and no
    /// other thread of the process sees a change.
    fn a_cradle_of_its_own() -> Result<(), String> {
        let answer = unsafe { syscall(SYS_KEYCTL, KEYCTL_JOIN_SESSION_KEYRING, 0, 0, 0, 0) };
        done(
            answer,
            "the thread could not be given a session keyring of its own",
        )
    }

    /// The key the user's keyring holds under a description, when it is
    /// the product's: found there, and carrying the product's word.
    fn ours(description: &[u8]) -> Option<c_long> {
        held_in(KEY_SPEC_USER_KEYRING, description)
            .filter(|id| permissions(*id as i32).is_ok_and(|word| word == THE_WORD))
    }

    /// The key the user's keyring holds under a description, as the blob
    /// a key file names.
    ///
    /// The kernel keeps one key under the product's description per user,
    /// and that key is what every index of the user is sealed with. The
    /// tests ask it under descriptions of their own: the product's key on
    /// the machine that runs the suite may be the one the user's index is
    /// sealed with, and a test that touched it would take it from under.
    #[cfg(test)]
    pub fn held_under(description: &[u8]) -> Option<c_long> {
        ours(description)
    }

    /// The key the user's keyring holds under the product's description.
    pub fn held() -> Option<c_long> {
        ours(DESCRIPTION)
    }

    /// Whether the kernel holds no key under an id.
    ///
    /// MEASURED on the CachyOS box on 2026-12-25: `KEYCTL_DESCRIBE` of a
    /// serial the kernel never handed out answers `ENOKEY` (126).
    pub fn absent(id: i32) -> bool {
        let mut buffer = [0u8; 512];
        matches!(
            described(id, &mut buffer),
            Err(why) if why.raw_os_error() == Some(ENOKEY)
        )
    }

    /// The key a keyring holds under a description, or none.
    ///
    /// A key the caller may not search is a key the caller does not
    /// find, so the answer is the key or nothing.
    pub fn held_in(ring: i32, description: &[u8]) -> Option<c_long> {
        let found = unsafe {
            syscall(
                SYS_KEYCTL,
                KEYCTL_SEARCH,
                ring as c_long,
                KEY_TYPE_USER.as_ptr() as *const c_char,
                description.as_ptr() as *const c_char,
                0,
            )
        };
        (found > 0).then_some(found)
    }

    /// Replace a key's payload, and nothing else about it.
    fn replace(id: c_long, secret: &[u8]) -> Result<(), String> {
        let answer = unsafe {
            syscall(
                SYS_KEYCTL,
                KEYCTL_UPDATE,
                id,
                secret.as_ptr() as *const c_void,
                secret.len() as c_long,
                0,
            )
        };
        done(
            answer,
            "the key in the kernel's keyring could not be replaced",
        )
    }

    /// Give the key the word it needs.
    fn set_perm(id: c_long) -> Result<(), String> {
        let answer = unsafe { syscall(SYS_KEYCTL, KEYCTL_SETPERM, id, THE_WORD as c_long, 0, 0) };
        done(answer, "the key's permissions could not be set")
    }

    /// Link a key into a keyring.
    ///
    /// A keyring holds one key per type and description: linking a key
    /// where another one answers to the same description displaces it.
    fn link(id: c_long, ring: i32) -> Result<(), String> {
        let answer = unsafe { syscall(SYS_KEYCTL, KEYCTL_LINK, id, ring as c_long, 0, 0) };
        done(
            answer,
            "the key could not be linked into the kernel's keyring",
        )
    }

    /// Take a key out of a keyring, whatever the kernel answers.
    fn unlink(id: c_long, ring: i32) {
        let _ = unsafe { syscall(SYS_KEYCTL, KEYCTL_UNLINK, id, ring as c_long, 0, 0) };
    }

    /// Take a key out of every keyring the product puts it in.
    ///
    /// For a key the product gives up on: one whose making failed
    /// halfway, or one a test made and is done with.
    pub fn discard(id: c_long) {
        for ring in [
            KEY_SPEC_USER_KEYRING,
            KEY_SPEC_SESSION_KEYRING,
            KEY_SPEC_THREAD_KEYRING,
        ] {
            unlink(id, ring);
        }
    }

    /// The kernel's answer to one `keyctl`, raw: the tests set their own
    /// stage with it, and read the keyrings to check that they did.
    #[cfg(test)]
    pub fn raw(option: c_long, a: c_long, b: c_long, c: c_long, d: c_long) -> c_long {
        unsafe { syscall(SYS_KEYCTL, option, a, b, c, d) }
    }

    /// A key added straight into a keyring, with no cradle and no word
    /// set: the way an earlier version added the product's key, and the
    /// way a session comes to hold a key the product did not make there.
    #[cfg(test)]
    pub fn add_straight_into(ring: i32, description: &[u8], secret: &[u8]) -> c_long {
        unsafe {
            syscall(
                SYS_ADD_KEY,
                KEY_TYPE_USER.as_ptr() as *const c_char,
                description.as_ptr() as *const c_char,
                secret.as_ptr() as *const c_void,
                secret.len() as c_long,
                ring as c_long,
            )
        }
    }

    /// Who may use the key: the permission word the kernel holds.
    ///
    /// The kernel's description is a LINE OF TEXT, not a struct: the
    /// type, the owner, the group, the permission word in hex, and the
    /// description, separated by semicolons.
    /// MEASURED on the CachyOS box on 2026-11-11: the answer came back
    /// as `user;1000;1000;3f3f0000;rgy-index-key` — the text, not the
    /// bytes — and reading it as bytes gave the ASCII of the text, which
    /// is how the first attempt got it wrong.
    pub fn permissions(id: i32) -> Result<u32, String> {
        let text = describe(id)?;
        let fourth = text
            .split(';')
            .nth(3)
            .ok_or_else(|| format!("the kernel's description of the key is short: {text:?}"))?;
        u32::from_str_radix(fourth.trim(), 16)
            .map_err(|e| format!("the kernel's permission word {fourth:?} is not a number: {e}"))
    }

    /// The kernel's description of a key, as its own text.
    pub fn describe(id: i32) -> Result<String, String> {
        let mut buffer = [0u8; 512];
        let read = described(id, &mut buffer)
            .map_err(|why| format!("the key could not be described: {why}"))?
            as usize;
        if read > buffer.len() {
            return Err(String::from(
                "the kernel's description of the key is longer than the buffer",
            ));
        }
        let text = String::from_utf8_lossy(&buffer[..read]).to_string();
        Ok(text.trim_end_matches('\0').to_string())
    }

    /// `KEYCTL_DESCRIBE` of one key: the bytes the kernel wrote, or its
    /// own error — so a caller can tell one refusal from another.
    fn described(id: i32, buffer: &mut [u8]) -> std::io::Result<c_long> {
        let answer = unsafe {
            syscall(
                SYS_KEYCTL,
                KEYCTL_DESCRIBE,
                id as c_long,
                buffer.as_mut_ptr() as *const c_void,
                buffer.len() as c_long,
                0,
            )
        };
        if answer < 0 {
            // The code is read where the call is, before anything else can set it.
            return Err(std::io::Error::last_os_error());
        }
        Ok(answer)
    }

    /// Take the secret out of the kernel's keyring.
    ///
    /// **The key's permissions are checked first**: a key the group or
    /// the others could read is a key the product must not open, because
    /// the whole point of the route is that the secret is the user's
    /// alone. The check is the kernel's own answer, read with the
    /// describe, and it is a refusal rather than a warning.
    pub fn take(id: i32) -> Result<Vec<u8>, String> {
        let permissions = permissions(id)?;
        if permissions & 0x0000_ffff != 0 {
            return Err(format!(
                "the key in the kernel's keyring is readable by the group or by others: \
                 {permissions:#010x}"
            ));
        }
        unsafe {
            // The key's payload is the index's key: thirty-two bytes. The
            // buffer is bigger so that a key that holds more than the
            // product expects is READ rather than silently truncated.
            let mut buffer = [0u8; 256];
            let answer = syscall(
                SYS_KEYCTL,
                KEYCTL_READ,
                id as c_long,
                buffer.as_mut_ptr() as *const c_void,
                buffer.len() as c_long,
                0,
            );
            let read = checked(
                answer,
                "the key could not be read from the kernel's keyring",
            )?;
            if read as usize > buffer.len() {
                return Err(format!(
                    "the key in the kernel's keyring is {} bytes, which is more than the \
                     product's key",
                    read
                ));
            }
            Ok(buffer[..read as usize].to_vec())
        }
    }
}

/// Protect a secret with the operating system.
///
/// On Linux this is the kernel's keyring: the secret goes into the
/// kernel, under the user's own keyring, and what comes back is the
/// key's id — four bytes that mean nothing outside the kernel and
/// nothing at all without the key.
#[cfg(target_os = "linux")]
pub fn protect(secret: &[u8]) -> Result<Vec<u8>, String> {
    let id = linux::store(secret)?;
    Ok(id.to_le_bytes().to_vec())
}

/// Unprotect a blob the operating system produced.
///
/// On Linux this reads the secret back out of the kernel's keyring.
#[cfg(target_os = "linux")]
pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
    if blob.len() != 4 {
        return Err(format!(
            "the keyring's handle is {} bytes, and it is four",
            blob.len()
        ));
    }
    let id = i32::from_le_bytes([blob[0], blob[1], blob[2], blob[3]]);
    linux::take(id)
}

/// The key the operating system already holds for the product, as the
/// blob a key file names — or nothing, where it holds none.
///
/// Windows protects every key on its own and holds none to share. Linux
/// keeps one key of the product's per user — the description is the
/// product's and not the index's — and every index of the user is sealed
/// with it: a store that minted a fresh secret where the kernel already
/// holds the key took it from under every index sealed with it.
#[cfg(target_os = "linux")]
pub fn held() -> Option<Vec<u8>> {
    linux::held().map(|id| (id as i32).to_le_bytes().to_vec())
}

/// The key the operating system already holds for the product: none.
#[cfg(not(target_os = "linux"))]
pub fn held() -> Option<Vec<u8>> {
    None
}

/// Whether the operating system no longer holds the key a blob names.
///
/// It is not a wrong key and not a refused one: the key is gone, and
/// nothing will bring it back. Linux is where it happens — the kernel's
/// keyring is memory — and the reader that is told so can say what
/// became of its index ([`gone_reason`]) instead of `Required key not
/// available`.
#[cfg(target_os = "linux")]
pub fn gone(blob: &[u8]) -> bool {
    blob.len() == 4 && linux::absent(i32::from_le_bytes([blob[0], blob[1], blob[2], blob[3]]))
}

/// Whether the operating system no longer holds the key a blob names.
///
/// Nowhere but Linux, so the answer is no.
#[cfg(not(target_os = "linux"))]
pub fn gone(_blob: &[u8]) -> bool {
    false
}

/// What became of a key the operating system no longer holds.
#[cfg(target_os = "linux")]
pub fn gone_reason() -> &'static str {
    "the kernel's keyring is memory, and a reboot empties it"
}

/// What became of a key the operating system no longer holds: nothing,
/// where no key is ever gone.
#[cfg(not(target_os = "linux"))]
pub fn gone_reason() -> &'static str {
    "no key is ever gone here"
}

/// The Linux half's tests, on the machine that runs them.
#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use std::ffi::c_long;
    use std::process::Command;

    use super::linux;

    /// A description of each test's own.
    ///
    /// The key of the product's own description sits in the user's
    /// keyring of whoever runs the suite, and a test that made its key
    /// under that description would replace it: on a machine the product
    /// serves, the suite would put a test's secret where the index's key
    /// was.
    const PLAIN: &[u8] = b"rgy-keyring-test-plain\0";
    const POSSESSION: &[u8] = b"rgy-keyring-test-possession\0";
    const HOME: &[u8] = b"rgy-keyring-test-home\0";
    const AGAIN: &[u8] = b"rgy-keyring-test-again\0";
    const SESSION: &[u8] = b"rgy-keyring-test-session\0";
    const STALE: &[u8] = b"rgy-keyring-test-stale\0";
    const READER: &[u8] = b"rgy-keyring-test-reader\0";
    const CRADLE: &[u8] = b"rgy-keyring-test-cradle\0";
    const REFUSED: &[u8] = b"rgy-keyring-test-refused\0";
    const SHARED: &[u8] = b"rgy-keyring-test-shared\0";
    const FOREIGN: &[u8] = b"rgy-keyring-test-foreign\0";
    const GONE: &[u8] = b"rgy-keyring-test-gone\0";
    /// A description no test stores a key under.
    const UNNAMED: &[u8] = b"rgy-keyring-test-unnamed\0";

    /// The kernel's word for a key as it comes: the possessor's bits and
    /// the user's view.
    const THE_KERNELS_WORD: u32 = 0x3f01_0000;

    /// The hosted runner's shape: a session keyring of this thread's own.
    ///
    /// A session keyring joined here belongs to the calling thread, and
    /// it is empty — MEASURED on the hosted runners and on the emulator
    /// on 2026-12-07 — so nothing in the user's keyring is possessed by
    /// the thread any more. The stage is checked, not assumed: a kernel
    /// that linked the user's keyrings into the new session would let
    /// the tests below pass without testing anything.
    fn the_stage() {
        let joined = linux::raw(linux::KEYCTL_JOIN_SESSION_KEYRING, 0, 0, 0, 0);
        assert!(
            joined > 0,
            "a session keyring of this thread's own is joined: {joined}"
        );
        let user = linux::raw(
            linux::KEYCTL_GET_KEYRING_ID,
            linux::KEY_SPEC_USER_KEYRING as c_long,
            0,
            0,
            0,
        );
        let user_session = linux::raw(
            linux::KEYCTL_GET_KEYRING_ID,
            linux::KEY_SPEC_USER_SESSION_KEYRING as c_long,
            0,
            0,
            0,
        );
        // A keyring read is an array of the linked keys' serial numbers.
        let mut linked = [0u32; 64];
        let read = linux::raw(
            linux::KEYCTL_READ,
            linux::KEY_SPEC_SESSION_KEYRING as c_long,
            linked.as_mut_ptr() as c_long,
            (linked.len() * size_of::<u32>()) as c_long,
            0,
        );
        assert!(
            read >= 0,
            "the session keyring of this thread is read: {read}"
        );
        let held = &linked[..read as usize / size_of::<u32>()];
        assert!(
            user > 0 && !held.contains(&(user as u32)),
            "the stage is the runner's: the session keyring must not hold the user's keyring; \
             it holds {held:?}"
        );
        assert!(
            user_session < 0 || !held.contains(&(user_session as u32)),
            "the stage is the runner's: the session keyring must not hold the user's session \
             keyring; it holds {held:?}"
        );
    }

    /// The bytes of a secret, as the reader's environment carries them.
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The secret a hex string names.
    fn unhex(text: &str) -> Vec<u8> {
        (0..text.len() / 2)
            .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).expect("a hex byte"))
            .collect()
    }

    /// The secret goes into the kernel and comes back out of it.
    ///
    /// And nobody else may use the key: the group's and the others'
    /// permission bits are empty, which is what the kernel's default
    /// gives a "user" key.
    ///
    /// The stage is the thread's own, as it is for every store here: the
    /// cradle the process was born in belongs to its login, and a suite
    /// run from a login that has ended — MEASURED on the CachyOS box on
    /// 2026-12-25, detached from an ssh session that closed — finds it
    /// revoked. A test that depended on it was red for a reason that was
    /// neither the store's nor the kernel's.
    #[test]
    fn the_secret_goes_into_the_kernel_and_comes_back() {
        the_stage();
        let secret = [7u8; 32];
        let id = linux::store_under(PLAIN, &secret).expect("the key is stored");
        let back = linux::take(id).expect("the key is read back");
        assert_eq!(back, secret.to_vec(), "the secret comes back as it went in");
        let permissions = linux::permissions(id).expect("the key is described");
        let text = linux::describe(id).expect("the key is described");
        eprintln!("the kernel's description of the key: {text:?}");
        eprintln!("the permission word it names: {permissions:#010x}");
        assert_eq!(
            permissions & 0x0000_00ff,
            0,
            "the others' bits are empty: {permissions:#010x}"
        );
        linux::discard(id as c_long);
    }

    /// The key is made — and read back — by a thread that does not possess
    /// the user's keyring.
    ///
    /// The rule the suite is here for. MEASURED on the hosted Ubuntu
    /// runners on 2026-12-07: the sealed-index tests failed there with
    /// "the key's permissions could not be set: Permission denied (os
    /// error 13)", because a job's session keyring does not reach the
    /// user's keyring, and a key added straight into the user's keyring
    /// is not possessed by the process that made it. The stage here is
    /// that one, and the store has to answer anyway: the key is born
    /// where the thread possesses it.
    #[test]
    fn a_thread_that_does_not_possess_its_users_keyring_can_still_store_the_key() {
        the_stage();
        let secret = [7u8; 32];
        let id = linux::store_under(POSSESSION, &secret).expect("the key is stored");
        let back = linux::take(id).expect("the key is read back");
        assert_eq!(back, secret.to_vec(), "the secret comes back as it went in");
        assert_eq!(
            linux::permissions(id).expect("the key is described"),
            linux::THE_WORD,
            "the possessor's bits and the user's, and nobody else's"
        );
        linux::discard(id as c_long);
    }

    /// The key lives in the user's keyring, and in the session's.
    ///
    /// The user's keyring is the home: it outlives the session, and a
    /// key left only in the session's would die with the login that
    /// wrote it. The session's keyring is the cradle: the processes of
    /// the session possess the key there, and they converge on it. The
    /// thread's keyring holds nothing — it belongs to one thread, and a
    /// key there is a key no other process can agree on.
    #[test]
    fn the_key_lives_in_the_users_keyring_and_in_the_sessions() {
        the_stage();
        let id = linux::store_under(HOME, &[7u8; 32]).expect("the key is stored");
        assert_eq!(
            linux::held_in(linux::KEY_SPEC_USER_KEYRING, HOME),
            Some(id as c_long),
            "the user's keyring holds the key"
        );
        assert_eq!(
            linux::held_in(linux::KEY_SPEC_SESSION_KEYRING, HOME),
            Some(id as c_long),
            "and so does the session's"
        );
        assert_eq!(
            linux::held_in(linux::KEY_SPEC_THREAD_KEYRING, HOME),
            None,
            "the thread's keyring does not"
        );
        linux::discard(id as c_long);
    }

    /// The second store replaces the payload and keeps the id.
    ///
    /// The id is what the other processes hold — it is what the key file
    /// on the disk carries — so a store that made a new key every time
    /// would take the ground from under every holder of the old id. Two
    /// tests of the end-to-end suite make the key at the same instant,
    /// and they have to agree on one key.
    #[test]
    fn the_second_store_replaces_the_payload_and_keeps_the_id() {
        the_stage();
        let first = linux::store_under(AGAIN, &[1u8; 32]).expect("the first is stored");
        let second = linux::store_under(AGAIN, &[2u8; 32]).expect("the second is stored");
        assert_eq!(
            first, second,
            "the id the first holder kept goes on naming the key"
        );
        assert_eq!(
            linux::take(first).expect("the key is read back"),
            vec![2u8; 32],
            "and the payload is the second one's"
        );
        assert_eq!(
            linux::held_in(linux::KEY_SPEC_USER_KEYRING, AGAIN),
            Some(first as c_long),
            "the user's keyring holds that key"
        );
        linux::discard(first as c_long);
    }

    /// A key the session already holds is the key the store answers with.
    ///
    /// This is the convergence two processes of one session rely on: the
    /// first of them has made the key and gone on to link it into the
    /// user's keyring; the second, which searched the user's keyring
    /// before that link, finds nothing there and adds the key into the
    /// session's keyring — where the key already is. `add_key` replaces
    /// that key's payload and answers with its id, so both processes hold
    /// one id and neither displaces the other. MEASURED on the hosted
    /// runners on 2026-12-07: two keys linked into the user's keyring
    /// under one description do not converge — the second displaces the
    /// first, which is gone.
    #[test]
    fn a_key_the_session_already_holds_is_the_key_the_store_answers_with() {
        the_stage();
        let held = linux::add_straight_into(linux::KEY_SPEC_SESSION_KEYRING, SESSION, &[3u8; 32]);
        assert!(held > 0, "the session's keyring holds a key: {held}");
        let id = linux::store_under(SESSION, &[4u8; 32]).expect("the key is stored");
        assert_eq!(
            id as c_long, held,
            "the store answers with the key the session already held"
        );
        assert_eq!(
            linux::take(id).expect("the key is read back"),
            vec![4u8; 32],
            "whose payload is the new secret"
        );
        assert_eq!(
            linux::held_in(linux::KEY_SPEC_USER_KEYRING, SESSION),
            Some(held),
            "and which the user's keyring holds"
        );
        assert_eq!(
            linux::permissions(id).expect("the key is described"),
            linux::THE_WORD,
            "with the product's word"
        );
        linux::discard(held);
    }

    /// A key an earlier version left behind is replaced.
    ///
    /// The earlier version added the key straight into the user's
    /// keyring and set its permissions there; where the process did not
    /// possess it — the hosted runners — the set was refused, and the key
    /// stayed with the kernel's word: found by the search, and refused to
    /// every change. It is not the product's key, and the product's key
    /// is made over it.
    #[test]
    fn a_key_an_earlier_version_left_behind_is_replaced() {
        the_stage();
        let stale = linux::add_straight_into(linux::KEY_SPEC_USER_KEYRING, STALE, &[9u8; 32]);
        assert!(stale > 0, "the stale key is added: {stale}");
        assert_eq!(
            linux::permissions(stale as i32),
            Ok(THE_KERNELS_WORD),
            "it keeps the kernel's word, as the runner leaves it"
        );
        let id = linux::store_under(STALE, &[7u8; 32]).expect("the product's key is made");
        assert_ne!(id as c_long, stale, "and it is a key of the product's own");
        assert_eq!(
            linux::take(id).expect("the key is read back"),
            vec![7u8; 32]
        );
        assert_eq!(
            linux::held_in(linux::KEY_SPEC_USER_KEYRING, STALE),
            Some(id as c_long),
            "the user's keyring holds the product's key, and not the stale one"
        );
        linux::discard(id as c_long);
    }

    /// A cradle that was taken away does not stop the store.
    ///
    /// A login's end revokes the session's keyring a process was born in
    /// (Arch's `pam_keyinit.so force revoke`), and a process that outlives
    /// its login goes on holding it. MEASURED on the CachyOS box on
    /// 2026-12-25: `add_key` into the revoked keyring answered `Key has
    /// been revoked (os error 128)`, and `rgy key init` failed with it
    /// wherever the kernel held no key of the product's to replace. The
    /// thread takes a cradle of its own, and the key is born there with
    /// everything a key needs — and its home is where it always was.
    #[test]
    fn a_cradle_that_was_taken_away_does_not_stop_the_store() {
        the_stage();
        assert_eq!(
            linux::raw(
                linux::KEYCTL_REVOKE,
                linux::KEY_SPEC_SESSION_KEYRING as c_long,
                0,
                0,
                0
            ),
            0,
            "the thread's cradle is revoked"
        );
        let secret = [7u8; 32];
        let refused = linux::add_straight_into(linux::KEY_SPEC_SESSION_KEYRING, REFUSED, &secret);
        assert!(
            refused < 0,
            "the stage is the measured one: the revoked cradle refuses a key ({refused})"
        );

        let id = linux::store_under(CRADLE, &secret)
            .expect("the key is stored without the cradle the thread was born in");
        assert_eq!(
            linux::take(id).expect("the key is read back"),
            secret.to_vec(),
            "the secret comes back as it went in"
        );
        assert_eq!(
            linux::permissions(id).expect("the key is described"),
            linux::THE_WORD,
            "the possessor's bits and the user's, and nobody else's"
        );
        assert_eq!(
            linux::held_in(linux::KEY_SPEC_USER_KEYRING, CRADLE),
            Some(id as c_long),
            "the user's keyring holds it: its home is not the cradle"
        );
        linux::discard(id as c_long);
    }

    /// The key the user's keyring already holds is the key a new index
    /// names.
    ///
    /// MEASURED on the CachyOS box on 2026-12-25: `key init` of a second
    /// index, under another index root, replaced the payload of the one
    /// key the kernel holds under the product's description, and the
    /// first index's query answered `the sealed bytes did not verify`.
    /// The store answers with the key the user's keyring holds, so the
    /// key store can name it instead of minting a secret over it.
    #[test]
    fn the_key_the_users_keyring_holds_is_the_key_a_new_index_names() {
        the_stage();
        if let Some(left) = linux::held_under(SHARED) {
            linux::discard(left);
        }
        let id = linux::store_under(SHARED, &[1u8; 32]).expect("the key is stored");
        assert_eq!(
            linux::held_under(SHARED),
            Some(id as c_long),
            "the user's keyring holds the product's key under the description"
        );
        assert_eq!(
            linux::held_under(UNNAMED),
            None,
            "and nothing under a description nothing was stored under"
        );

        // A key under a description with the kernel's word is not the
        // product's, whatever keyring holds it.
        if let Some(left) = linux::held_in(linux::KEY_SPEC_USER_KEYRING, FOREIGN) {
            linux::discard(left);
        }
        let foreign = linux::add_straight_into(linux::KEY_SPEC_USER_KEYRING, FOREIGN, &[9u8; 32]);
        assert!(foreign > 0, "the foreign key is added: {foreign}");
        assert_eq!(
            linux::held_under(FOREIGN),
            None,
            "a key with the kernel's word is not the product's"
        );
        linux::discard(foreign);
        linux::discard(id as c_long);
    }

    /// A serial the kernel holds no key under.
    ///
    /// MEASURED on the CachyOS box on 2026-12-25: `KEYCTL_DESCRIBE` of 1
    /// and of `i32::MAX` answered `Required key not available`. The serials
    /// are the kernel's to hand out, so the candidates are asked and not
    /// trusted.
    fn a_serial_nobody_holds() -> i32 {
        [i32::MAX, i32::MAX - 1, 1]
            .into_iter()
            .find(|id| linux::describe(*id).is_err())
            .expect("the kernel holds no key under some serial")
    }

    /// A key the kernel no longer holds is gone, and a held one is not.
    ///
    /// The reboot's shape: the kernel's keyring is memory, and the id a
    /// key file carries names nothing after the next boot.
    #[test]
    fn a_key_the_kernel_no_longer_holds_is_gone() {
        the_stage();
        let id = linux::store_under(GONE, &[7u8; 32]).expect("the key is stored");
        assert!(
            !super::gone(&id.to_le_bytes()),
            "a key the kernel holds is not gone"
        );
        assert!(
            super::gone(&a_serial_nobody_holds().to_le_bytes()),
            "a key the kernel holds no key under is gone"
        );
        assert!(
            !super::gone(b"short"),
            "and a blob that is not an id names nothing"
        );
        linux::discard(id as c_long);
    }

    /// A process that does not possess the key reads it by its id.
    ///
    /// The daemon's place: another process of the same user, in a
    /// session of its own. It is run as a child of this test, so the
    /// child is this very binary asked for one test; the child joins a
    /// session keyring of its own first, and then reads — which it can
    /// only do through the key's USER bits, since nothing it holds
    /// reaches the key. A word that gave the user nothing would pass
    /// every other test here and fail this one.
    #[test]
    fn the_reader_reads_a_key_it_does_not_possess() {
        const ID: &str = "RGY_KEYRING_READER_ID";
        const SECRET: &str = "RGY_KEYRING_READER_SECRET";

        if let Ok(text) = std::env::var(ID) {
            let id: i32 = text.parse().expect("the id is a number");
            let joined = linux::raw(linux::KEYCTL_JOIN_SESSION_KEYRING, 0, 0, 0, 0);
            assert!(
                joined > 0,
                "the reader joins a session of its own: {joined}"
            );
            assert_eq!(
                linux::held_in(linux::KEY_SPEC_SESSION_KEYRING, READER),
                None,
                "and its session does not hold the key"
            );
            assert_eq!(
                linux::permissions(id).expect("the key is described"),
                linux::THE_WORD,
                "the key's word gives the user everything"
            );
            assert_eq!(
                linux::take(id).expect("the key is read by its id"),
                unhex(&std::env::var(SECRET).expect("the secret is named")),
                "and the secret is the one that was stored"
            );
            return;
        }

        the_stage();
        let secret = [5u8; 32];
        let id = linux::store_under(READER, &secret).expect("the key is stored");
        let status = Command::new(std::env::current_exe().expect("this binary's path"))
            .args([
                "--exact",
                "adapters::keyring::linux_tests::the_reader_reads_a_key_it_does_not_possess",
            ])
            .env(ID, id.to_string())
            .env(SECRET, hex(&secret))
            .status()
            .expect("the reader runs");
        assert!(
            status.success(),
            "a process that does not possess the key reads it by its id: {status}"
        );
        linux::discard(id as c_long);
    }
}

/// The Windows half: DPAPI.
#[cfg(windows)]
mod dpapi {
    use std::ffi::c_void;
    use std::ptr;

    /// A length and the bytes it counts.
    ///
    /// The platform takes a pointer and a length, and the blob carries
    /// both — a pointer that can be null is a pointer that can be wrong,
    /// and a length that does not belong to the pointer is a length that
    /// does not.
    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    /// Never show a dialog.
    ///
    /// The design's promise is that the tool never asks, and a keyring
    /// that opened a dialog would break it in the middle of a login.
    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            data_in: *const DataBlob,
            description: *const u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *const c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
        fn CryptUnprotectData(
            data_in: *const DataBlob,
            description: *mut *mut u16,
            entropy: *const DataBlob,
            reserved: *mut c_void,
            prompt: *const c_void,
            flags: u32,
            data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(handle: *mut c_void) -> *mut c_void;
    }

    /// Protect a secret.
    pub fn protect(secret: &[u8]) -> Result<Vec<u8>, String> {
        let input = DataBlob {
            cb_data: secret.len() as u32,
            pb_data: secret.as_ptr() as *mut u8,
        };
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        // SAFETY: both blobs point at live memory for the length they
        // carry, and the output blob is the platform's to fill.
        let ok = unsafe {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(String::from(
                "the operating system refused to protect the key",
            ));
        }
        let bytes = unsafe { take(output) };
        Ok(bytes)
    }

    /// Unprotect a blob.
    pub fn unprotect(blob: &[u8]) -> Result<Vec<u8>, String> {
        let input = DataBlob {
            cb_data: blob.len() as u32,
            pb_data: blob.as_ptr() as *mut u8,
        };
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        // SAFETY: the same shape as the protect call, with the output
        // blob empty for the platform to fill.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(String::from(
                "the operating system refused to unprotect the key",
            ));
        }
        let bytes = unsafe { take(output) };
        Ok(bytes)
    }

    /// The bytes of a blob the platform filled, and the memory given back.
    ///
    /// SAFETY: the blob was filled by the platform, and the memory it
    /// points at is the platform's to give back.
    unsafe fn take(blob: DataBlob) -> Vec<u8> {
        let bytes =
            unsafe { std::slice::from_raw_parts(blob.pb_data, blob.cb_data as usize) }.to_vec();
        unsafe {
            LocalFree(blob.pb_data.cast::<c_void>());
        }
        bytes
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// The keyring round-trips a secret.
    ///
    /// And it round-trips it EXACTLY: a keyring that returned a different
    /// secret would seal the index with a key nobody can open it with.
    #[test]
    fn the_keyring_round_trips_a_secret() {
        let secret = b"the index's key, thirty-two bytes!!";
        let blob = protect(secret).expect("the keyring protects");
        assert_ne!(blob, secret.to_vec(), "the blob is not the secret");
        let back = unprotect(&blob).expect("the keyring unprotects");
        assert_eq!(back, secret.to_vec());
    }

    /// A blob that was changed does not open.
    #[test]
    fn a_changed_blob_does_not_open() {
        let mut blob = protect(b"the index's key").expect("the keyring protects");
        let last = blob.len() - 1;
        blob[last] ^= 0xff;
        assert!(unprotect(&blob).is_err());
    }

    /// Bytes that are not a blob do not open.
    #[test]
    fn bytes_that_are_not_a_blob_do_not_open() {
        assert!(unprotect(b"not a blob at all").is_err());
    }
}
