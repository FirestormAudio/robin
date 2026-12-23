//! An allocator that can be told to stop. A single call in a rule can ask for more memory than there is, and the
//! interpreter's own limit is only looked at between calls.
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed};

struct Capped;

#[global_allocator]
static ALLOCATOR: Capped = Capped;
static ON: AtomicBool = AtomicBool::new(false);
static LEFT: AtomicIsize = AtomicIsize::new(0);

/// From now on, this process ends if it needs `bytes` more than it has.
pub fn cap(bytes: usize) {
    LEFT.store(bytes as isize, Relaxed);
    ON.store(true, Relaxed);
}

/// Whether `size` more bytes are allowed, which then count as used.
fn take(size: usize) -> bool {
    if !ON.load(Relaxed) {
        return true;
    }
    let size = isize::try_from(size).unwrap_or(isize::MAX);
    let fits = LEFT.fetch_update(Relaxed, Relaxed, |left| left.checked_sub(size).filter(|left| *left >= 0)).is_ok();
    // The message about this needs some memory too.
    fits || size < 4096
}

fn give(size: usize) {
    if ON.load(Relaxed) {
        LEFT.fetch_add(size as isize, Relaxed);
    }
}

/// `pointer`, for which `size` was taken, unless the system had no memory.
fn checked(pointer: *mut u8, size: usize) -> *mut u8 {
    if pointer.is_null() {
        give(size);
    }
    pointer
}

// SAFETY: the system's allocator does all the work, or null says that there was no memory.
unsafe impl GlobalAlloc for Capped {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let size = layout.size();
        if take(size) { checked(unsafe { System.alloc(layout) }, size) } else { std::ptr::null_mut() }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let size = layout.size();
        if take(size) { checked(unsafe { System.alloc_zeroed(layout) }, size) } else { std::ptr::null_mut() }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        give(layout.size());
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if !take(size) {
            return std::ptr::null_mut();
        }
        let new = checked(unsafe { System.realloc(pointer, layout, size) }, size);
        if !new.is_null() {
            give(layout.size());
        }
        new
    }
}
