//! Peak heap bounds for the index build and the largest MCP response, as multiples of the
//! source bytes of a generated tree. Only Rust allocations are counted, so the C parsers'
//! own memory is outside these bounds.
//!
//! Each bound leaves less than one source size of room above the measured peak, so an
//! operation that holds one more full copy of the tree exceeds it.

use cxpak::budget::counter::TokenCounter;
use cxpak::commands::serve::{build_index, handle_tool_call, SharedSnapshot};
use serde_json::json;
use std::alloc::{GlobalAlloc, Layout, System};
use std::fmt::Write;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};

struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn add(bytes: usize) {
    PEAK.fetch_max(LIVE.fetch_add(bytes, Relaxed) + bytes, Relaxed);
}

// SAFETY: every call is forwarded to `System` with the caller's own pointer and layout.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc(layout);
        if !ptr.is_null() {
            add(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        System.dealloc(ptr, layout);
        LIVE.fetch_sub(layout.size(), Relaxed);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let new_ptr = System.realloc(ptr, layout, new_size);
        if !new_ptr.is_null() {
            // Old and new blocks can both be resident while the contents move.
            add(new_size);
            LIVE.fetch_sub(layout.size(), Relaxed);
        }
        new_ptr
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

/// The counters are process wide, so one measuring test runs at a time.
static SERIAL: Mutex<()> = Mutex::new(());

/// The result of `op` and the most it held at once above what was live before it.
fn peak_of<T>(op: impl FnOnce() -> T) -> (T, usize) {
    let base = LIVE.load(Relaxed);
    PEAK.store(base, Relaxed);
    let out = op();
    (out, PEAK.load(Relaxed) - base)
}

const FILES: usize = 400;
const FUNCTIONS: usize = 40;

fn source_path(root: &Path, file: usize) -> std::path::PathBuf {
    root.join(format!("src/shape_{file}.rs"))
}

/// Write a Rust tree whose functions call each other, and return its size in bytes.
fn write_tree(root: &Path) -> usize {
    git2::Repository::init(root).unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    let mut bytes = 0;
    for file in 0..FILES {
        let mut text = format!("pub struct Shape{file} {{ pub side: u64 }}\nimpl Shape{file} {{\n");
        for n in 0..FUNCTIONS {
            let (next, after) = ((n + 1) % FUNCTIONS, (n + 2) % FUNCTIONS);
            write!(
                text,
                "    /// Folds the input with the side length of this shape.\n    \
                     pub fn step_{file}_{n}(&self, input: u64) -> u64 {{\n        \
                         let scaled = input.wrapping_mul(self.side).wrapping_add({n});\n        \
                         let rotated = scaled.rotate_left(7) ^ 0x5a5a_5a5a;\n        \
                         self.step_{file}_{next}(rotated) + self.step_{file}_{after}(scaled)\n    \
                     }}\n"
            )
            .unwrap();
        }
        text.push_str("}\n");
        bytes += text.len();
        std::fs::write(source_path(root, file), text).unwrap();
    }
    bytes
}

/// One full copy of the generated tree's content, as the planted regression.
fn copy_of_tree(root: &Path) -> Vec<String> {
    (0..FILES)
        .map(|file| std::fs::read_to_string(source_path(root, file)).unwrap())
        .collect()
}

/// Assert that `op` stays within `bound`, and that the bound is tight enough to fail when
/// `op` also holds a copy of the tree.
fn assert_bounded<T>(what: &str, root: &Path, bound: usize, mut op: impl FnMut() -> T) {
    let (out, peak) = peak_of(&mut op);
    drop(out);
    assert!(peak <= bound, "{what}: peak {peak} exceeds {bound}");
    let (out, planted) = peak_of(|| {
        let copy = copy_of_tree(root);
        let out = op();
        drop(copy);
        out
    });
    drop(out);
    assert!(
        planted > bound,
        "{what}: peak {planted} with a planted copy is within {bound}; tighten the bound"
    );
}

#[test]
fn index_build_peak_is_bounded() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    // Every build loads its own tokenizer tables, whatever the size of the tree.
    let (_, tokenizer) = peak_of(TokenCounter::new);
    let dir = tempfile::tempdir().unwrap();
    let source = write_tree(dir.path());
    let cache = dir.path().join(".cxpak");
    // The build holds one set of per-file buffers for each worker, so the count is fixed.
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(4)
        .build()
        .unwrap();
    let build = || pool.install(|| build_index(dir.path()).unwrap());

    assert_bounded(
        "cold build",
        dir.path(),
        tokenizer + source * 43 / 4,
        || {
            if cache.exists() {
                std::fs::remove_dir_all(&cache).unwrap();
            }
            build()
        },
    );
    assert_bounded("warm build", dir.path(), tokenizer + source * 47 / 5, build);
}

#[test]
fn call_graph_response_peak_is_bounded() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let source = write_tree(dir.path());
    let index = build_index(dir.path()).unwrap();
    let snapshot: SharedSnapshot = Arc::new(RwLock::new(None));

    assert_bounded("call_graph response", dir.path(), source / 2, || {
        let response = handle_tool_call(
            Some(json!(1)),
            "cxpak_graph",
            &json!({"op": "call_graph"}),
            &index,
            dir.path(),
            &snapshot,
        );
        let frame = serde_json::to_string(&response).unwrap();
        assert!(
            frame.contains("omitted") && frame.len() < 4 * cxpak::util::MAX_LIST_BYTES,
            "the edge list is cut at the list cap"
        );
        frame
    });
}
