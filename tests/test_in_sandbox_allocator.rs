// machopo: V8's memory in its sandbox, given by the embedder. In its own file,
// as the allocator is the whole process's.
#![cfg(feature = "v8_enable_sandbox")]

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};

use v8::machopo::{
  InSandboxAllocator, commit_sandbox_pages, decommit_sandbox_pages,
  reserve_sandbox_pages, set_in_sandbox_allocator,
};

const PAGE: usize = 1 << 16;
const ALL: usize = 256 * PAGE;

/// Hands out one part after another, none twice.
static BASE: OnceLock<usize> = OnceLock::new();
static NEXT: AtomicUsize = AtomicUsize::new(0);
static ZEROED: AtomicUsize = AtomicUsize::new(0);
static FREED: AtomicUsize = AtomicUsize::new(0);

extern "C" fn allocate(length: usize, zeroed: bool) -> *mut c_void {
  if length > ALL / 4 {
    return std::ptr::null_mut();
  }
  ZEROED.fetch_add(zeroed.into(), Ordering::SeqCst);
  let at = NEXT.fetch_add(length.next_multiple_of(64), Ordering::SeqCst);
  assert!(at + length <= ALL);
  (BASE.get().unwrap() + at) as *mut c_void
}

extern "C" fn free(data: *mut c_void) {
  if !data.is_null() {
    assert!(
      (*BASE.get().unwrap()..BASE.get().unwrap() + ALL).contains(&data.addr())
    );
    FREED.fetch_add(1, Ordering::SeqCst);
  }
}

extern "C" fn out_of_memory() -> ! {
  std::process::abort()
}

#[test]
fn v8_takes_its_memory_in_the_sandbox_from_the_embedder() {
  v8::V8::initialize_platform(
    v8::new_unprotected_default_platform(0, false).make_shared(),
  );
  v8::V8::initialize();
  let base = reserve_sandbox_pages(ALL, PAGE).unwrap();
  assert!(base.addr().get().is_multiple_of(PAGE));
  // More than the sandbox is.
  assert!(reserve_sandbox_pages(1 << 46, PAGE).is_none());
  let bytes = base.cast::<u8>();
  unsafe {
    assert!(commit_sandbox_pages(base, ALL));
    bytes.write_bytes(7, 3 * PAGE);
    // The middle one of three, zeros again.
    let middle = bytes.add(PAGE);
    assert!(decommit_sandbox_pages(middle.cast::<c_void>(), PAGE));
    assert!(commit_sandbox_pages(middle.cast::<c_void>(), PAGE));
    let seen = |page: usize| {
      let page = NonNull::slice_from_raw_parts(bytes.add(page * PAGE), PAGE);
      let first = page.as_ref()[0];
      assert!(page.as_ref().iter().all(|&byte| byte == first));
      first
    };
    assert_eq!([seen(0), seen(1), seen(2)], [7, 0, 7]);
    bytes.write_bytes(0, 3 * PAGE);
    BASE.set(base.addr().get()).unwrap();
    set_in_sandbox_allocator(InSandboxAllocator {
      allocate,
      free,
      out_of_memory,
    });
  }
  {
    let isolate = &mut v8::Isolate::new(Default::default());
    let store = v8::ArrayBuffer::new_backing_store(isolate, 1000);
    let at = store.data().unwrap().addr().get() - base.addr().get();
    assert!(at < ALL && ZEROED.load(Ordering::SeqCst) >= 1);
    let freed = FREED.load(Ordering::SeqCst);
    drop(store);
    assert_eq!(FREED.load(Ordering::SeqCst), freed + 1);
    // One that isn't to be zeroed, and one there is no room for.
    let zeroed = ZEROED.load(Ordering::SeqCst);
    let modes = v8::BackingStoreOnFailureMode::ReturnNull;
    let new = |isolate: &mut v8::Isolate, length| unsafe {
      v8::ArrayBuffer::new_backing_store_uninitialized(isolate, length, modes)
    };
    assert!(new(isolate, 1000).is_some());
    assert_eq!(ZEROED.load(Ordering::SeqCst), zeroed);
    assert!(new(isolate, ALL).is_none());
  }
}
