//! CoreFoundation objects, the language of macOS libraries.

use std::{ffi::c_void, ptr::null};

pub type Ref = *const c_void;

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: c_void;
    fn CFArrayCreate(allocator: Ref, values: *const Ref, count: isize, callbacks: *const c_void) -> Ref;
    fn CFArrayGetCount(array: Ref) -> isize;
    fn CFArrayGetValueAtIndex(array: Ref, index: isize) -> Ref;
    fn CFEqual(one: Ref, other: Ref) -> u8;
    fn CFGetTypeID(object: Ref) -> usize;
    fn CFNumberCreate(allocator: Ref, kind: isize, value: *const i32) -> Ref;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(number: Ref, kind: isize, value: *mut i32) -> u8;
    fn CFRelease(object: Ref);
    fn CFStringCreateWithBytes(allocator: Ref, text: *const u8, size: isize, encoding: u32, external: u8) -> Ref;
    fn CFStringGetCString(string: Ref, buffer: *mut u8, size: isize, encoding: u32) -> u8;
    fn CFStringGetTypeID() -> usize;
}

pub const UTF8: u32 = 0x0800_0100;
const SINT32: isize = 3;

/// An object that has to be released. It can also be null.
pub struct Object(pub Ref);

// SAFETY: another thread gets a finished object that nobody changes, and CoreFoundation counts references atomically.
unsafe impl Send for Object {}
// SAFETY: the same.
unsafe impl Sync for Object {}

impl Drop for Object {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the object is ours: a function with Create or Copy in its name
            // returned it, or we retained it ourselves (CFRetain). We release it once.
            unsafe { CFRelease(self.0) };
        }
    }
}

pub fn text(text: &str) -> Object {
    // SAFETY: the length is correct, and macOS copies the bytes.
    Object(unsafe { CFStringCreateWithBytes(null(), text.as_ptr(), text.len() as isize, UTF8, 0) })
}

pub fn number(value: i32) -> Object {
    // SAFETY: SINT32 means that one i32 will be read.
    Object(unsafe { CFNumberCreate(null(), SINT32, &value) })
}

pub fn array(items: &[Object]) -> Object {
    let items: Vec<_> = items.iter().map(|item| item.0).collect();
    // SAFETY: `items` and its objects live until the call ends, then the array retains them (kCFTypeArrayCallBacks).
    Object(unsafe { CFArrayCreate(null(), items.as_ptr(), items.len() as isize, &raw const kCFTypeArrayCallBacks) })
}

/// Everything in the array. An item lives while the array itself does.
pub fn each(array: &Object) -> impl Iterator<Item = Ref> {
    // SAFETY: the array lives while there is a reference to it.
    let count = if array.0.is_null() { 0 } else { unsafe { CFArrayGetCount(array.0) } };
    // SAFETY: `at` is less than the length of the array.
    (0..count).map(|at| unsafe { CFArrayGetValueAtIndex(array.0, at) })
}

// Below, `value` is a live object or null.

pub unsafe fn same(value: Ref, other: Ref) -> bool {
    // SAFETY: both objects are there, and both are alive.
    !value.is_null() && !other.is_null() && unsafe { CFEqual(value, other) != 0 }
}

pub unsafe fn integer(value: Ref) -> Option<i32> {
    let mut number = 0;
    // SAFETY: first we check the kind of the object, and SINT32 means that one i32 will be written.
    unsafe { !value.is_null() && CFGetTypeID(value) == CFNumberGetTypeID() && CFNumberGetValue(value, SINT32, &mut number) != 0 }
        .then_some(number)
}

pub unsafe fn string(value: Ref) -> Option<String> {
    let mut buffer = [0; 1024];
    // SAFETY: first we check the kind of the object, and no more than 1024 bytes are written, `buffer` has that many.
    let good = unsafe {
        !value.is_null() && CFGetTypeID(value) == CFStringGetTypeID() && CFStringGetCString(value, buffer.as_mut_ptr(), 1024, UTF8) != 0
    };
    good.then(|| String::from_utf8_lossy(buffer.split(|&byte| byte == 0).next().unwrap_or_default()).into_owned())
}
