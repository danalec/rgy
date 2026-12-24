// SPDX-License-Identifier: AGPL-3.0-only

//! Whole-disk FSEvents stream, directory granularity, replayable by event id.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_int, c_void};

use rgy_par::mpsc::Sender;
use rgy_par::sync::{Mutex, OnceCell};

use crate::event::Event;

/// `kFSEventStreamCreateFlagNoDefer` (0x2): the framework delivers an event
/// as soon as it happens instead of waiting for the latency window to
/// close. It is *not* `kFSEventStreamCreateFlagFileEvents` (0x10), so the
/// stream stays directory-granular: it names the folder whose contents
/// changed, not the item that changed.
const CREATE_FLAG_NO_DEFER: u32 = 0x2;

// `RTLD_LAZY`: the framework's symbols are resolved on first use, not on
// load. `dlfcn.h`.
const RTLD_LAZY: c_int = 0x1;

// `QOS_CLASS_USER_INITIATED`: the queue the stream's callback runs on.
// `sys/qos.h`.
const QOS_CLASS_USER_INITIATED: u32 = 0x19;

/// A stream's callback context.
///
/// The callback runs on a GCD queue — a thread the Rust runtime does not
/// own — so the context is shared across threads and has to be `Sync`. The
/// sender is behind a lock, which is what makes it so: `std`'s channel
/// sender is `Send` but not `Sync`, and the tree's own one is both.
struct Info {
    tx: Mutex<Sender<Vec<Event>>>,
    stream: u32,
}

#[repr(C)]
struct Context {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
}

type Callback = extern "C" fn(*mut c_void, *mut c_void, usize, *mut c_void, *const u32, *const u64);

/// CoreServices (and the CoreFoundation it brings) are loaded on first use,
/// not linked: CoreFoundation's initializer costs every process that links
/// it ~1 ms at launch, and only the daemon watches the disk.
struct Api {
    create: unsafe extern "C" fn(
        *const c_void,
        Callback,
        *const Context,
        *const c_void,
        u64,
        f64,
        u32,
    ) -> *mut c_void,
    set_queue: unsafe extern "C" fn(*mut c_void, *mut c_void),
    start: unsafe extern "C" fn(*mut c_void) -> u8,
    stop: unsafe extern "C" fn(*mut c_void),
    invalidate: unsafe extern "C" fn(*mut c_void),
    release: unsafe extern "C" fn(*mut c_void),
    current_id: unsafe extern "C" fn() -> u64,
    string: unsafe extern "C" fn(*const c_void, *const i8, u32) -> *const c_void,
    array: unsafe extern "C" fn(
        *const c_void,
        *const *const c_void,
        isize,
        *const c_void,
    ) -> *const c_void,
    array_callbacks: *const c_void,
    cf_release: unsafe extern "C" fn(*const c_void),
}

// Function pointers and a constant's address: fine to share.
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

fn api() -> &'static Api {
    static API: OnceCell<Api> = OnceCell::new();
    API.get_or_init(|| unsafe {
        let open = |path: &CStr| {
            let h = dlopen(path.as_ptr(), RTLD_LAZY);
            assert!(!h.is_null(), "cannot load {path:?}");
            h
        };
        let (cs, cf) = (
            open(c"/System/Library/Frameworks/CoreServices.framework/CoreServices"),
            open(c"/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation"),
        );
        Api {
            create: sym(cs, c"FSEventStreamCreate"),
            set_queue: sym(cs, c"FSEventStreamSetDispatchQueue"),
            start: sym(cs, c"FSEventStreamStart"),
            stop: sym(cs, c"FSEventStreamStop"),
            invalidate: sym(cs, c"FSEventStreamInvalidate"),
            release: sym(cs, c"FSEventStreamRelease"),
            current_id: sym(cs, c"FSEventsGetCurrentEventId"),
            string: sym(cf, c"CFStringCreateWithCString"),
            array: sym(cf, c"CFArrayCreate"),
            array_callbacks: sym(cf, c"kCFTypeArrayCallBacks"),
            cf_release: sym(cf, c"CFRelease"),
        }
    })
}

/// A symbol of a loaded image, as `T` (a function pointer, or a data
/// symbol's address).
unsafe fn sym<T>(h: *mut c_void, name: &CStr) -> T {
    let p = unsafe { dlsym(h, name.as_ptr()) };
    assert!(!p.is_null(), "missing {name:?}");
    unsafe { core::mem::transmute_copy(&p) }
}

/// The newest event id on the system.
pub fn current_id() -> u64 {
    unsafe { (api().current_id)() }
}

unsafe extern "C" {
    // The dynamic loader: the frameworks are loaded on first use, not
    // linked. `dlfcn.h`.
    fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dispatch_queue_create(label: *const i8, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
    fn dispatch_queue_attr_make_with_qos_class(
        attr: *const c_void,
        qos: u32,
        relative_priority: i32,
    ) -> *const c_void;
}

extern "C" fn release_info(info: *const c_void) {
    if !info.is_null() {
        unsafe { drop(Box::from_raw(info as *mut Info)) };
    }
}

extern "C" fn on_events(
    _s: *mut c_void,
    info: *mut c_void,
    n: usize,
    paths: *mut c_void,
    flags: *const u32,
    ids: *const u64,
) {
    let info = unsafe { &*(info as *const Info) };
    let paths = paths as *const *const i8;
    let batch = (0..n)
        .map(|i| unsafe {
            Event {
                path: CStr::from_ptr(*paths.add(i)).to_bytes().to_vec(),
                flags: *flags.add(i),
                id: *ids.add(i),
                stream: info.stream,
            }
        })
        .collect();
    let _ = info.tx.lock().unwrap().send(batch);
}

/// A running stream; dropping it stops it.
pub struct Stream(*mut c_void);

// The stream is only started and stopped, never shared mid-call.
unsafe impl Send for Stream {}
unsafe impl Sync for Stream {}

/// The stream is what the feed keeps alive: dropping it stops the feed,
/// and a stopped feed is a daemon that stopped noticing changes.
impl crate::feed::KeepAlive for Stream {}

impl Drop for Stream {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let a = api();
                (a.stop)(self.0);
                (a.invalidate)(self.0);
                (a.release)(self.0);
            }
        }
    }
}

/// Watch `root_path` (normalized absolute path, falling back to `/`) from `since`.
/// Batches of directory-level events, stamped with `stream`, arrive on `tx` until
/// the returned stream is dropped.
pub fn watch(
    root_path: &[u8],
    since: u64,
    latency: f64,
    tx: Sender<Vec<Event>>,
    stream: u32,
) -> Stream {
    let a = api();
    let mut c_buf = if root_path.is_empty() || root_path.contains(&0) {
        Vec::from(b"/\0".as_slice())
    } else {
        let mut v = Vec::with_capacity(root_path.len() + 1);
        v.extend_from_slice(root_path);
        v.push(0);
        v
    };
    unsafe {
        let root = (a.string)(
            core::ptr::null(),
            c_buf.as_mut_ptr().cast::<i8>(),
            0x0800_0100,
        );
        let arr = (a.array)(core::ptr::null(), &root, 1, a.array_callbacks);
        let raw_info = Box::into_raw(Box::new(Info {
            tx: Mutex::new(tx),
            stream,
        })) as *mut c_void;
        // CoreServices invokes `release_info` once the stream is released and
        // any in-flight callbacks finish, dropping the channel sender cleanly.
        let ctx = Context {
            version: 0,
            info: raw_info,
            retain: core::ptr::null(),
            release: release_info as *const c_void,
            copy_description: core::ptr::null(),
        };
        // Not IgnoreSelf: linked into an app, the app's own renames and moves
        // are exactly what its search must see.
        let s = (a.create)(
            core::ptr::null(),
            on_events,
            &ctx,
            arr,
            since,
            latency,
            CREATE_FLAG_NO_DEFER,
        );
        (a.cf_release)(arr);
        (a.cf_release)(root);
        if s.is_null() {
            release_info(raw_info);
            return Stream(core::ptr::null_mut());
        }
        // The callback only copies paths out, but it must not queue behind
        // busy threads (a first build runs on every core at user-initiated
        // QoS): fseventsd drops what a client falls behind on, and the drop
        // costs a relist of every folder changed since the last sync.
        let qos = QOS_CLASS_USER_INITIATED;
        let q = dispatch_queue_create(
            c"rgy.discovery-macos.fsevents".as_ptr(),
            dispatch_queue_attr_make_with_qos_class(core::ptr::null(), qos, 0),
        );
        (a.set_queue)(s, q);
        if !q.is_null() {
            dispatch_release(q);
        }
        (a.start)(s);
        Stream(s)
    }
}
