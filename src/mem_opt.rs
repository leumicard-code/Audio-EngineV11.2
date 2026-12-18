// ============================================================================
// mem_opt.rs — Low-RAM glibc Arena Tuning & Heap Reclaim Helpers (Zero Crates)
// ============================================================================

#[cfg(target_env = "gnu")]
mod imp {
    extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
        fn malloc_trim(pad: usize) -> i32;
    }

    const M_ARENA_MAX: i32 = -8;
    const M_MMAP_THRESHOLD: i32 = -3;

    pub fn configure_allocator() {
        unsafe {
            let _ = mallopt(M_ARENA_MAX, 2);
            let _ = mallopt(M_MMAP_THRESHOLD, 128 * 1024);
        }
    }

    pub fn trim() {
        unsafe {
            let _ = malloc_trim(0);
        }
    }
}

#[cfg(not(target_env = "gnu"))]
mod imp {
    pub fn configure_allocator() {}
    pub fn trim() {}
}

pub use imp::{configure_allocator, trim};
