//! machopo: an embedder heap of machopo's own (not cppgc's) marking with V8's major
//! GCs as cppgc's does in Chrome's unified heap, through machopo's patch to V8
//! (`v8/include/v8-machopo.h`, in machopo's V8 fork) and the glue's C functions for
//! it (`src/binding.cc`). Thin: the embedder's heap and its rules are machopo's
//! `bindings`'; this module only gives V8's side Rust types.
//!
//! - **Marking.** V8 starts the embedder heap's marking with its own,
//!   advances it with each of its steps, asks whether it is done before it
//!   finishes, and ends it once both are ([`EmbedderMarking`],
//!   [`set_embedder_marking`]). The heap's used bytes count with cppgc's
//!   ([`report_embedder_used_size`]).
//! - **Wrappers.** A wrapper holds its object's address with a tag of
//!   [`FIRST_TAG`]`..=`[`LAST_TAG`] (one per type; [`wrap`], [`unwrap`]):
//!   V8's marking threads hand the object to the embedder heap's marking as
//!   they mark the wrapper, and its write barrier, young generation and
//!   heap snapshot leave it alone. The objects never move.
//! - **References to wrappers.** An object refers to its wrapper with a
//!   droppable `TracedReference` in a [`TracedSlot`] in the object
//!   ([`TracedSlot::set_droppable`]): the embedder heap's marking threads
//!   mark it into V8's worklists ([`TracedMarker`]); V8's scavenge may drop
//!   an unmodified wrapper nothing else holds, and asks the embedder to
//!   reset the reference ([`RootsHandler`]).
//! - **Workers.** The embedder heap's parallel work runs on V8's platform
//!   ([`post_job`]), sharing its workers, as cppgc's does.
//! - **Heap snapshots.** The embedder adds its objects to a heap snapshot
//!   as V8's public `EmbedderGraph` has them, each object's node merged
//!   with its wrapper's ([`BuildEmbedderGraph`],
//!   [`add_build_embedder_graph_callback`]): cppgc's graph builder leaves
//!   machopo's objects out.
//!
//! Callbacks from C++ abort the process on a panic: it can't unwind there.
//!
//! Only with pointer compression: the patch tells machopo's objects from
//! cppgc's by their entries' tags in the `CppHeapPointerTable`.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_void};
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{self, NonNull};

// V8's layout, from its headers (`machopo_layout.h`): what is read in place.
use crate::binding::{
  v8__machopo__kCageAlignment as CAGE_ALIGNMENT,
  v8__machopo__kCppHeapPointerIndexShift as INDEX_SHIFT,
  v8__machopo__kCppHeapPointerPayloadShift as PAYLOAD_SHIFT,
  v8__machopo__kCppHeapPointerTagShift as TAG_SHIFT,
  v8__machopo__kFirstJSApiObjectType as FIRST_JS_API_OBJECT_TYPE,
  v8__machopo__kFirstNonstringType as FIRST_NONSTRING_TYPE,
  v8__machopo__kHashNotComputedMask as HASH_NOT_COMPUTED,
  v8__machopo__kHeapObjectTag as HEAP_OBJECT_TAG,
  v8__machopo__kIsNotInternalizedMask as NOT_INTERNALIZED,
  v8__machopo__kIsolateCppHeapPointerTableOffset as CPP_HEAP_POINTER_TABLE_OFFSET,
  v8__machopo__kJSObjectHeaderSize as JS_OBJECT_HEADER_SIZE,
  v8__machopo__kJSSpecialApiObjectType as JS_SPECIAL_API_OBJECT_TYPE,
  v8__machopo__kLastJSApiObjectType as LAST_JS_API_OBJECT_TYPE,
  v8__machopo__kMapInstanceTypeOffset as MAP_INSTANCE_TYPE_OFFSET,
  v8__machopo__kNameHashOffset as NAME_HASH_OFFSET,
  v8__machopo__kSeqOneByteStringTag as SEQ_ONE_BYTE_STRING,
  v8__machopo__kSmiShift as SMI_SHIFT,
  v8__machopo__kStringHeaderSize as STRING_HEADER_SIZE,
  v8__machopo__kStringLengthOffset as STRING_LENGTH_OFFSET,
  v8__machopo__kStringRepresentationAndEncodingMask as STRING_REPRESENTATION_AND_ENCODING,
  v8__machopo__kStringRepresentationMask as STRING_REPRESENTATION,
  v8__machopo__kThinStringTag as THIN_STRING,
};
use crate::cppgc::{Heap, TracedSlot};
use crate::isolate::RealIsolate;
use crate::support::Opaque;
use crate::{
  Data, FunctionCallback, FunctionTemplate, Isolate, Local, Object, PinScope,
  Platform, Private, SideEffectType, Signature, TracedReference,
  UnsafeRawIsolatePtr, Value,
};

/// The first of the tags of wrappers holding an embedder heap's object
/// (`v8::machopo::kFirstTag`).
pub const FIRST_TAG: u16 = 0x4000;
/// The last of them (`v8::machopo::kLastTag`).
pub const LAST_TAG: u16 = 0x4fff;

/// `v8::machopo::EmbedderMarking`'s methods, which the glue's
/// `RustEmbedderMarking` calls with its data (`RustEmbedderMarking::Fns`;
/// copied as it is made).
#[repr(C)]
struct MarkingFns {
  initialize: unsafe extern "C" fn(*mut c_void),
  start: unsafe extern "C" fn(*mut c_void),
  advance: unsafe extern "C" fn(*mut c_void, f64, bool) -> bool,
  is_done: unsafe extern "C" fn(*mut c_void) -> bool,
  end: unsafe extern "C" fn(*mut c_void) -> usize,
  new_local: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
  hand: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
  publish: unsafe extern "C" fn(*mut c_void, *mut c_void),
  is_local_empty: unsafe extern "C" fn(*mut c_void, *mut c_void) -> bool,
  delete_local: unsafe extern "C" fn(*mut c_void, *mut c_void),
}

/// `RustJobTask::Fns` in the glue (copied as the task is made).
#[repr(C)]
struct JobFns {
  run: unsafe extern "C" fn(*mut c_void, *mut JobDelegate),
  max_concurrency: unsafe extern "C" fn(*mut c_void, usize) -> usize,
  drop: unsafe extern "C" fn(*mut c_void),
}

type ResetRootFn =
  unsafe extern "C" fn(*mut c_void, *mut c_void, *const RootHandle);
type TryResetRootFn =
  unsafe extern "C" fn(*mut c_void, *mut c_void, *const RootHandle) -> bool;

unsafe extern "C" {
  fn v8__machopo__EmbedderMarking__NEW(
    data: *mut c_void,
    fns: *const MarkingFns,
  ) -> *mut c_void;
  fn v8__machopo__EmbedderMarking__DELETE(marking: *mut c_void);
  fn v8__machopo__FinishMarking(isolate: *mut RealIsolate);
  fn v8__machopo__SetEmbedderMarking(heap: *const Heap, marking: *mut c_void);
  fn v8__machopo__ReportEmbedderUsedSize(
    isolate: *mut RealIsolate,
    used: usize,
  );
  fn v8__machopo__Wrap(
    isolate: *mut RealIsolate,
    wrapper: *const Object,
    object: *mut c_void,
    tag: u16,
  );
  fn v8__machopo__Object__Clone(
    isolate: *mut RealIsolate,
    object: *const Object,
  ) -> *const Object;
  fn v8__machopo__FunctionTemplate__NewWithCache(
    isolate: *mut RealIsolate,
    callback: FunctionCallback,
    cache: *const Private,
    signature_or_null: *const Signature,
    length: i32,
    side_effect_type: SideEffectType,
  ) -> *const FunctionTemplate;
  fn v8__machopo__Unwrap(
    isolate: *mut RealIsolate,
    wrapper: *const Object,
    tag: u16,
  ) -> *mut c_void;
  fn v8__machopo__TracedReference__SetDroppable(
    isolate: *mut RealIsolate,
    slot: *mut TracedReference<Data>,
    value: *const Object,
  );
  fn v8__machopo__TracedReference__ResetIfSame(
    slot: *mut TracedReference<Data>,
    handle: *const RootHandle,
  ) -> bool;
  fn v8__machopo__TracedMarker__NEW(isolate: *mut RealIsolate) -> *mut c_void;
  fn v8__machopo__TracedMarker__DELETE(marker: *mut c_void);
  fn v8__machopo__TracedMarker__Mark(
    marker: *mut c_void,
    reference: *const TracedReference<Data>,
  );
  fn v8__machopo__TracedMarker__Publish(marker: *mut c_void);
  fn v8__machopo__Platform__PostJob(
    platform: *const Platform,
    user_blocking: bool,
    data: *mut c_void,
    fns: *const JobFns,
  ) -> *mut c_void;
  fn v8__machopo__JobHandle__NotifyConcurrencyIncrease(handle: *mut c_void);
  fn v8__machopo__JobHandle__Cancel(handle: *mut c_void);
  fn v8__machopo__JobDelegate__ShouldYield(delegate: *mut JobDelegate) -> bool;
  fn v8__machopo__JobDelegate__NotifyConcurrencyIncrease(
    delegate: *mut JobDelegate,
  );
  fn v8__machopo__RootsHandler__NEW(
    isolate: *mut RealIsolate,
    data: *mut c_void,
    reset_root: ResetRootFn,
    try_reset_root: TryResetRootFn,
  ) -> *mut c_void;
  fn v8__machopo__RootsHandler__DELETE(
    isolate: *mut RealIsolate,
    handler: *mut c_void,
  );
  fn v8__HeapProfiler__AddBuildEmbedderGraphCallback(
    isolate: *mut RealIsolate,
    callback: BuildEmbedderGraphFn,
    data: *mut c_void,
  );
  fn v8__HeapProfiler__RemoveBuildEmbedderGraphCallback(
    isolate: *mut RealIsolate,
    callback: BuildEmbedderGraphFn,
    data: *mut c_void,
  );
  fn v8__EmbedderGraph__AddNode(
    graph: *mut RawEmbedderGraph,
    name: *const c_char,
    name_len: usize,
    size: usize,
    address: *const c_void,
    detachedness: u8,
    wrapper: *mut RawGraphNode,
    is_root: bool,
  ) -> *mut RawGraphNode;
  fn v8__EmbedderGraph__V8Node(
    graph: *mut RawEmbedderGraph,
    value: *const Value,
  ) -> *mut RawGraphNode;
  fn v8__EmbedderGraph__AddEdge(
    graph: *mut RawEmbedderGraph,
    from: *mut RawGraphNode,
    to: *mut RawGraphNode,
    name: *const c_char,
    weak: bool,
  );
}

/// Runs `f` for a call from C++: a panic aborts (it can't unwind there).
fn from_cxx<R>(f: impl FnOnce() -> R) -> R {
  catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| std::process::abort())
}

// --- Marking -----------------------------------------------------------------

/// The embedder heap's side of V8's major GCs (`v8::machopo::EmbedderMarking`).
/// V8 calls `initialize`, `start`, `advance`, `is_done` and `end` on the
/// isolate's thread; the locals' functions on its marking threads, each local
/// on one thread at a time (the marking state holding it).
pub trait EmbedderMarking: Sync + 'static {
  /// A marking thread's list of the objects it hands over.
  type Local: Send + 'static;

  /// A major GC's marking initializes (`CppHeap::InitializeMarking`): V8 may
  /// call `new_local` and hand over objects from this point on, but V8's
  /// marking worklists, barriers and traced handles are not ready yet, so no
  /// background thread may construct a `TracedMarker` until `start`.
  fn initialize(&self);

  /// A major GC's marking starts (`CppHeap::StartMarking`): V8's marking
  /// worklists, barriers and traced handles are initialized and concurrent
  /// embedder marking may begin.
  fn start(&self);

  /// Marks for up to `max_duration_ms`, what V8's step leaves after
  /// cppgc's (all that is left `in_atomic_pause`): whether nothing is left.
  fn advance(&self, max_duration_ms: f64, in_atomic_pause: bool) -> bool;

  /// Whether nothing is left now (V8's locals published).
  fn is_done(&self) -> bool;

  /// Both sides are done, in the pause, after V8 cleared what died: the
  /// embedder heap's used bytes after the marking, its live ones (what it
  /// marked, and what it allocated meanwhile), which V8 counts as its size
  /// from now on and sets its next limits from.
  fn end(&self) -> usize;

  /// A marking thread's local, as V8 makes its marking state; none if the
  /// heap doesn't mark now.
  fn new_local(&self) -> Option<Self::Local>;

  /// V8 marked a wrapper holding `object` with one of the tags
  /// ([`wrap`]'s address).
  fn hand(local: &mut Self::Local, object: NonNull<c_void>);

  /// The objects handed over on this thread, for the heap's marking.
  fn publish(local: &mut Self::Local);

  fn is_local_empty(local: &Self::Local) -> bool;
}

/// An embedder marking set on an isolate's `CppHeap`
/// ([`set_embedder_marking`]): unset when dropped, after finishing a major
/// GC that runs (with the marking: it ends as in any GC), as Chrome
/// finishes its GC before it detaches a `CppHeap`. No V8 thread calls it
/// after.
pub struct EmbedderMarkingRegistration {
  isolate: *mut RealIsolate,
  heap: *const Heap,
  glue: *mut c_void,
  marking: *mut c_void,
  drop_marking: unsafe fn(*mut c_void),
}

/// Sets `marking` as the embedder heap's marking of `isolate`'s major GCs,
/// from the next one on.
///
/// # Safety
///
/// The registration is dropped on the isolate's thread, before the isolate
/// is.
///
/// # Panics
///
/// If the isolate has no `CppHeap`.
pub unsafe fn set_embedder_marking<M: EmbedderMarking>(
  isolate: &mut Isolate,
  marking: Box<M>,
) -> EmbedderMarkingRegistration {
  let heap = ptr::from_ref(
    isolate
      .get_cpp_heap()
      .expect("the isolate was created with a CppHeap"),
  );
  let marking = Box::into_raw(marking);
  let fns = MarkingFns {
    initialize: initialize::<M>,
    start: start::<M>,
    advance: advance::<M>,
    is_done: is_done::<M>,
    end: end::<M>,
    new_local: new_local::<M>,
    hand: hand::<M>,
    publish: publish::<M>,
    is_local_empty: is_local_empty::<M>,
    delete_local: delete_local::<M>,
  };
  /// Drops the `Box<M>` at `marking`.
  unsafe fn drop_box<M>(marking: *mut c_void) {
    // SAFETY: as the caller promises: `Box::into_raw` of a `Box<M>`,
    // dropped once.
    drop(unsafe { Box::from_raw(marking.cast::<M>()) });
  }
  // SAFETY: `marking` lives until the registration drops it, after the
  // glue's object is detached and deleted; the glue copies `fns`; the
  // isolate's own `CppHeap`, on its thread.
  let glue = unsafe {
    let glue =
      v8__machopo__EmbedderMarking__NEW(marking.cast(), &raw const fns);
    v8__machopo__SetEmbedderMarking(heap, glue);
    glue
  };
  EmbedderMarkingRegistration {
    isolate: isolate.as_real_ptr(),
    heap,
    glue,
    marking: marking.cast(),
    drop_marking: drop_box::<M>,
  }
}

impl Drop for EmbedderMarkingRegistration {
  fn drop(&mut self) {
    // SAFETY: on the isolate's thread, before the isolate goes (as
    // `set_embedder_marking`'s caller promised). Once V8's GC that runs is
    // finished (its concurrent markers joined) and the heap no longer has
    // the glue's marking, no V8 thread calls it: it is deleted, and the
    // marking with it (its locals went with V8's marking states).
    unsafe {
      v8__machopo__FinishMarking(self.isolate);
      v8__machopo__SetEmbedderMarking(self.heap, ptr::null_mut());
      v8__machopo__EmbedderMarking__DELETE(self.glue);
      (self.drop_marking)(self.marking);
    }
  }
}

/// # Safety
///
/// `data` is a registration's marking, alive while V8 calls.
unsafe fn marking<'a, M>(data: *mut c_void) -> &'a M {
  // SAFETY: as the caller promises.
  unsafe { &*data.cast::<M>() }
}

unsafe extern "C" fn initialize<M: EmbedderMarking>(data: *mut c_void) {
  // SAFETY: V8 calls with the registration's data.
  from_cxx(|| unsafe { marking::<M>(data) }.initialize());
}

unsafe extern "C" fn start<M: EmbedderMarking>(data: *mut c_void) {
  // SAFETY: V8 calls with the registration's data.
  from_cxx(|| unsafe { marking::<M>(data) }.start());
}

unsafe extern "C" fn advance<M: EmbedderMarking>(
  data: *mut c_void,
  max_duration_ms: f64,
  in_atomic_pause: bool,
) -> bool {
  from_cxx(|| {
    // SAFETY: as `start`.
    unsafe { marking::<M>(data) }.advance(max_duration_ms, in_atomic_pause)
  })
}

unsafe extern "C" fn is_done<M: EmbedderMarking>(data: *mut c_void) -> bool {
  // SAFETY: as `start`.
  from_cxx(|| unsafe { marking::<M>(data) }.is_done())
}

unsafe extern "C" fn end<M: EmbedderMarking>(data: *mut c_void) -> usize {
  // SAFETY: as `start`.
  from_cxx(|| unsafe { marking::<M>(data) }.end())
}

unsafe extern "C" fn new_local<M: EmbedderMarking>(
  data: *mut c_void,
) -> *mut c_void {
  from_cxx(|| {
    // SAFETY: as `start`. The local is a box V8 gives back to the locals'
    // functions, then to `delete_local`, once.
    unsafe { marking::<M>(data) }
      .new_local()
      .map_or(ptr::null_mut(), |local| {
        Box::into_raw(Box::new(local)).cast()
      })
  })
}

/// # Safety
///
/// `local` is from `new_local`, not deleted yet, used by one thread at a
/// time (the marking state that holds it).
unsafe fn local<'a, M: EmbedderMarking>(
  local: *mut c_void,
) -> &'a mut M::Local {
  // SAFETY: as the caller promises.
  unsafe { &mut *local.cast::<M::Local>() }
}

// The glue never calls the locals' functions with a null local, and passes
// null data: they don't read it.

unsafe extern "C" fn hand<M: EmbedderMarking>(
  _: *mut c_void,
  handoff: *mut c_void,
  object: *mut c_void,
) {
  from_cxx(|| {
    if let Some(object) = NonNull::new(object) {
      // SAFETY: a local of `new_local`'s, its marking state's.
      M::hand(unsafe { local::<M>(handoff) }, object);
    }
  });
}

unsafe extern "C" fn publish<M: EmbedderMarking>(
  _: *mut c_void,
  handoff: *mut c_void,
) {
  // SAFETY: as `hand`.
  from_cxx(|| M::publish(unsafe { local::<M>(handoff) }));
}

unsafe extern "C" fn is_local_empty<M: EmbedderMarking>(
  _: *mut c_void,
  handoff: *mut c_void,
) -> bool {
  // SAFETY: as `hand`.
  from_cxx(|| M::is_local_empty(unsafe { local::<M>(handoff) }))
}

unsafe extern "C" fn delete_local<M: EmbedderMarking>(
  _: *mut c_void,
  handoff: *mut c_void,
) {
  // SAFETY: a local of `new_local`'s, deleted once.
  from_cxx(|| drop(unsafe { Box::from_raw(handoff.cast::<M::Local>()) }));
}

/// Tells V8 the embedder heap's used bytes are `used` now: it counts them
/// with cppgc's, and on growth may start, advance or finish a major GC now,
/// calling the embedder marking.
pub fn report_embedder_used_size(isolate: &mut Isolate, used: usize) {
  // SAFETY: the isolate, on its thread.
  unsafe { v8__machopo__ReportEmbedderUsedSize(isolate.as_real_ptr(), used) };
}

// --- Wrappers ----------------------------------------------------------------

/// Wraps `wrapper` with the embedder heap's `object`, tagged `tag`: V8
/// hands `object` to the embedder marking ([`EmbedderMarking::hand`]) as
/// it marks the wrapper.
///
/// # Safety
///
/// `object` is what the embedder marking takes it for, for as long as the
/// wrapper lives.
///
/// # Panics
///
/// (V8's `CHECK`, which aborts.) Unless `wrapper` is an API wrapper (an
/// object of a `FunctionTemplate`'s) and `tag` is one of
/// [`FIRST_TAG`]`..=`[`LAST_TAG`].
pub unsafe fn wrap(
  isolate: &mut Isolate,
  wrapper: Local<Object>,
  object: NonNull<c_void>,
  tag: u16,
) {
  // SAFETY: the isolate, on its thread, and a handle of it; the patch
  // checks the rest.
  unsafe {
    v8__machopo__Wrap(isolate.as_real_ptr(), &*wrapper, object.as_ptr(), tag);
  }
}

/// The object `wrapper` holds with `tag` ([`wrap`]), if it holds one with
/// that tag: none for another tag's, or for an object that isn't an API
/// wrapper (the patch checks).
pub fn unwrap(
  isolate: &mut Isolate,
  wrapper: Local<Object>,
  tag: u16,
) -> Option<NonNull<c_void>> {
  // machopo: an API wrapper (every wrapper made from a template) read here, as
  // V8's header inlines `Object::Unwrap`, not a C++ call: a getter's whole
  // floor is a few of those. Debug builds check it against the glue's.
  let object = match unsafe { unwrap_inline(isolate, wrapper, tag) } {
    Some(object) => object,
    // Another object (V8 checks what it is).
    None => NonNull::new(unsafe {
      v8__machopo__Unwrap(isolate.as_real_ptr(), &*wrapper, tag)
    }),
  };
  debug_assert_eq!(object, unsafe {
    NonNull::new(v8__machopo__Unwrap(isolate.as_real_ptr(), &*wrapper, tag))
  });
  object
}

/// `wrapper`'s object if it is an API wrapper, read as V8's header reads
/// it (`Internals::CanHaveInternalField`, `internal::ReadCppHeapPointerField`):
/// its map's instance type checked, then its `CppHeapPointerHandle`, the
/// isolate's table's entry, the entry's tag (`object_of`). `None` for
/// another object (`Some(None)` for an API wrapper of no object of `tag`'s).
///
/// # Safety
///
/// `isolate` is `wrapper`'s, on its thread.
#[inline(always)]
unsafe fn unwrap_inline(
  isolate: &Isolate,
  wrapper: Local<Object>,
  tag: u16,
) -> Option<Option<NonNull<c_void>>> {
  // SAFETY: a handle's location holds its heap object's tagged address,
  // whose map (compressed, in its cage) holds its instance type.
  unsafe {
    let object = *(&*wrapper as *const Object).cast::<usize>();
    let map = (object & !(CAGE_ALIGNMENT - 1))
      + ((object - HEAP_OBJECT_TAG) as *const u32).read() as usize;
    let instance_type =
      ((map - HEAP_OBJECT_TAG + MAP_INSTANCE_TYPE_OFFSET) as *const u16).read();
    if instance_type != JS_SPECIAL_API_OBJECT_TYPE
      && !(FIRST_JS_API_OBJECT_TYPE..=LAST_JS_API_OBJECT_TYPE)
        .contains(&instance_type)
    {
      return None;
    }
    Some(object_of(isolate, object, tag))
  }
}

/// The object of `tag`'s the API wrapper at tagged address `object` holds:
/// its `CppHeapPointerHandle` (after its header), the isolate's table's
/// entry for it, the entry's tag compared.
///
/// # Safety
///
/// `isolate` is the wrapper's, on its thread, and `object` is an API
/// wrapper's address (one of the instance types `unwrap_inline` checks).
#[inline(always)]
unsafe fn object_of(
  isolate: &Isolate,
  object: usize,
  tag: u16,
) -> Option<NonNull<c_void>> {
  // SAFETY: an API wrapper's handle field follows its header, and the
  // isolate's table holds its entry, read atomically as V8 does.
  let entry = unsafe {
    let handle =
      ((object - HEAP_OBJECT_TAG + JS_OBJECT_HEADER_SIZE) as *const u32).read();
    let table = *(isolate.as_real_ptr() as *const u8)
      .add(CPP_HEAP_POINTER_TABLE_OFFSET)
      .cast::<*const std::sync::atomic::AtomicUsize>();
    (*table.add((handle >> INDEX_SHIFT) as usize))
      .load(std::sync::atomic::Ordering::Relaxed)
  };
  // The tag in the low 16 bits, shifted by one over the marking bit
  // (masked off: one comparison, whichever the bit is); the null handle's
  // entry, all zeros, fails it.
  let actual = u32::from(entry as u16) & !1;
  let first = u32::from(tag) << TAG_SHIFT;
  if actual == first {
    NonNull::new((entry >> PAYLOAD_SHIFT) as *mut c_void)
  } else {
    None
  }
}

/// machopo: [`unwrap`] of a call's receiver that V8's signature checked: an
/// object of a `FunctionTemplate`'s, or a global proxy whose global is one
/// (V8's `IsCompatibleReceiver`), so a `JSAPIObjectWithEmbedderSlots` or a
/// `JSSpecialObject`, whose handle follows the header alike: its map isn't
/// read again (V8's header's `Object::Unwrap` doesn't read it either). Its
/// handle, the table's entry and the entry's tag are, as [`unwrap`]'s: a
/// wrapper wrapping nothing yet, or another tag's object, gives `None`.
/// Debug builds check it against the glue's.
///
/// It holds with V8's sandbox, where whoever wrote over V8's heap chose what
/// is read here as the handle: any 32 bits are an index in the table (V8
/// asserts it holds them all), which is outside the sandbox, and an entry
/// with the tag is an object of that tag's, alive (V8 marks both at once, and
/// takes the entries it didn't mark away in the same pause). So it may be
/// another object than the receiver's, of the type asked for, or `None`.
///
/// # Safety
///
/// `wrapper` is a receiver that a callback's `Signature` checked (or an
/// interceptor's holder, an object of its template's).
#[inline(always)]
pub unsafe fn unwrap_receiver(
  isolate: &mut Isolate,
  wrapper: Local<Object>,
  tag: u16,
) -> Option<NonNull<c_void>> {
  // SAFETY: the isolate, on its thread, and its handle of an API wrapper,
  // as the caller promises.
  let object = unsafe {
    object_of(isolate, *(&*wrapper as *const Object).cast::<usize>(), tag)
  };
  debug_assert_eq!(object, unsafe {
    NonNull::new(v8__machopo__Unwrap(isolate.as_real_ptr(), &*wrapper, tag))
  });
  object
}

/// machopo: `string`'s characters if it is a sequential one-byte string, or a
/// thin one (an internalized string's forward) to one, read in place as
/// V8's header reads a string's fields (`Internals::kStringResourceOffset`
/// is the first byte past the header): the map's instance type, the length
/// after the hash, the characters after the length. `None` for another
/// representation (cons, sliced, external, two-byte), which V8's
/// `ValueView` reads. Debug builds check it against `ValueView`'s.
///
/// A pointer, not a slice: with V8's sandbox, whoever broke V8 may write them
/// at any time, from another thread too, so they are to be copied, each read
/// once, and only the copy looked at.
///
/// # Safety
///
/// `string` is `isolate`'s. The characters are there while no GC runs: a GC
/// may move the string (or free a thin string's forward).
#[inline(always)]
pub unsafe fn one_byte_chars(
  isolate: &Isolate,
  string: &crate::String,
) -> Option<*const [u8]> {
  // SAFETY: as `unwrap_inline`'s: a handle's location holds its string's
  // tagged address, whose map (compressed, in its cage) holds its instance
  // type; a string's length follows its map and hash, a sequential one's
  // characters its length, a thin one's forward (compressed) its length.
  let chars = unsafe {
    let mut object = *(string as *const crate::String).cast::<usize>();
    let cage = object & !(CAGE_ALIGNMENT - 1);
    let field =
      |object: usize, offset: usize| object - HEAP_OBJECT_TAG + offset;
    let mut forwarded = false;
    loop {
      let map = cage + (field(object, 0) as *const u32).read() as usize;
      let instance_type = ((map - HEAP_OBJECT_TAG + MAP_INSTANCE_TYPE_OFFSET)
        as *const u16)
        .read();
      if instance_type >= FIRST_NONSTRING_TYPE {
        break None;
      }
      match instance_type & STRING_REPRESENTATION_AND_ENCODING {
        SEQ_ONE_BYTE_STRING => {
          let length =
            (field(object, STRING_LENGTH_OFFSET) as *const u32).read();
          break Some(std::ptr::slice_from_raw_parts(
            field(object, STRING_HEADER_SIZE) as *const u8,
            length as usize,
          ));
        }
        // An internalized string's forward is never another forward.
        tag if tag & STRING_REPRESENTATION == THIN_STRING && !forwarded => {
          forwarded = true;
          object = cage
            + (field(object, STRING_HEADER_SIZE) as *const u32).read() as usize;
        }
        _ => break None,
      }
    }
  };
  #[cfg(debug_assertions)]
  if let Some(chars) = chars {
    // SAFETY: as the caller promises, `string` is `isolate`'s and alive.
    let view = unsafe { crate::ValueView::new_from_ref(isolate, string) };
    match view.data() {
      // Where they are, not what: they may be written meanwhile.
      crate::ValueViewData::OneByte(bytes) => {
        assert!(chars.is_empty() || std::ptr::eq(chars, bytes))
      }
      crate::ValueViewData::TwoByte(_) => {
        panic!("a one-byte string read as two-byte")
      }
    }
  }
  #[cfg(not(debug_assertions))]
  let _ = isolate;
  chars
}

/// machopo: a copy of `from`, characters in V8's heap, each read once, in
/// words: volatile, as the compiler may otherwise read `from` again in place
/// of the copy, and find something else there (`one_byte_chars`).
pub(crate) fn copy_out<T: Character>(from: &[T]) -> Vec<T> {
  /// A word read at any address.
  #[repr(C, packed)]
  struct Unaligned(u64);
  const WORD: usize = size_of::<u64>();
  let per_word = WORD / size_of::<T>();
  let words = from.len() / per_word;
  let mut copy = Vec::<T>::with_capacity(from.len());
  // SAFETY: every read lies in `from` and every write in the capacity, all
  // of it written then; a word's bytes are characters, of which any is valid.
  unsafe {
    let to = copy.as_mut_ptr();
    for index in 0..words {
      let word = from
        .as_ptr()
        .cast::<Unaligned>()
        .add(index)
        .read_volatile()
        .0;
      to.cast::<u64>().add(index).write_unaligned(word);
    }
    for index in words * per_word..from.len() {
      to.add(index)
        .write(from.as_ptr().add(index).read_volatile());
    }
    copy.set_len(from.len());
  }
  copy
}

/// A V8 string's character: any bits are one.
pub(crate) trait Character: Copy {}
impl Character for u8 {}
impl Character for u16 {}

/// machopo: `value` as a string if it is one, told as V8's header tells
/// (`Value::IsString`, inline there: a heap object whose map's instance
/// type is below `Internals::kFirstNonstringType`), with no call into V8.
/// Debug builds check it against V8's own call.
#[inline(always)]
pub fn as_string<'s>(
  value: Local<'s, Value>,
) -> Option<Local<'s, crate::String>> {
  // SAFETY: as `unwrap_inline`'s: a handle's location holds its value's
  // tagged address (a small integer's low bit is clear), whose map
  // (compressed, in its cage) holds its instance type.
  let is_string = unsafe {
    let object = *(&*value as *const Value).cast::<usize>();
    object & HEAP_OBJECT_TAG != 0 && {
      let cage = object & !(CAGE_ALIGNMENT - 1);
      let map =
        cage + ((object - HEAP_OBJECT_TAG) as *const u32).read() as usize;
      let instance_type = ((map - HEAP_OBJECT_TAG + MAP_INSTANCE_TYPE_OFFSET)
        as *const u16)
        .read();
      instance_type < FIRST_NONSTRING_TYPE
    }
  };
  debug_assert_eq!(is_string, value.is_string());
  // SAFETY: a string, checked above.
  is_string.then(|| unsafe { Local::cast_unchecked(value) })
}

/// machopo: an internalized string's hash field, none for a string that
/// isn't internalized. An internalized string is the one object of its
/// characters in the isolate (`StringTable`), so two that are the same
/// object are the same string, and V8 computed its hash as it interned it
/// (`Name::raw_hash_field`, the 32 bits after the map: the hash, or an
/// array index's value, with `Name::kHashNotComputedMask` clear;
/// `kIsNotInternalizedMask` of the map's instance type,
/// `src/objects/instance-type.h`). Read in place, with no call into V8.
#[inline(always)]
pub fn internalized_hash(string: Local<'_, crate::String>) -> Option<u32> {
  // SAFETY: as `as_string`'s: a handle's location holds its value's tagged
  // address, a string's (a heap object's), whose map holds its instance
  // type and whose second word is its hash field.
  unsafe {
    let object = *(&*string as *const crate::String).cast::<usize>();
    let cage = object & !(CAGE_ALIGNMENT - 1);
    let map = cage + ((object - HEAP_OBJECT_TAG) as *const u32).read() as usize;
    let instance_type =
      ((map - HEAP_OBJECT_TAG + MAP_INSTANCE_TYPE_OFFSET) as *const u16).read();
    if instance_type & NOT_INTERNALIZED != 0 {
      return None;
    }
    let hash =
      ((object - HEAP_OBJECT_TAG + NAME_HASH_OFFSET) as *const u32).read();
    // The layout checked against V8's own answer: a field that holds a
    // hash (`Name::HashFieldType::kHash`) holds it past its two type bits.
    debug_assert!(
      hash & 3 != 2 || (hash >> 2) as i32 == string.get_identity_hash().get()
    );
    (hash & HASH_NOT_COMPUTED == 0).then_some(hash)
  }
}

/// machopo: `value` as a small integer if it is one (a Smi: V8's tagged
/// value with `kSmiTag`, 31 bits with pointer compression,
/// `Internals::SmiValue`), with no call into V8: what most integer
/// arguments are. `None` for a heap number, which V8's `Number::Value`
/// reads. Debug builds check it against V8's own calls.
#[inline(always)]
pub fn as_smi(value: Local<'_, Value>) -> Option<i32> {
  // SAFETY: as `unwrap_inline`'s: a handle's location holds its value's
  // tagged address; a Smi's low bit is clear (`kSmiTag`, `kSmiTagSize`) and
  // its value the 32 bits above it (`kSmiShiftSize` is 0 with pointer
  // compression, where `kSmiValueSize` is 31).
  let smi = unsafe {
    let tagged = *(&*value as *const Value).cast::<usize>();
    (tagged & HEAP_OBJECT_TAG == 0).then(|| (tagged as u32 as i32) >> SMI_SHIFT)
  };
  debug_assert_eq!(smi, {
    let int32: Option<Local<'_, crate::Int32>> = value
      .is_int32()
      .then(|| unsafe { Local::cast_unchecked(value) });
    // An int32 that is no Smi is a heap number.
    int32.map(|int32| int32.value()).filter(|_| smi.is_some())
  });
  smi
}

/// A shallow copy of `object` (V8's `Object::Clone`): a new wrapper from a
/// boilerplate one, as Blink's `V8PerContextData::CreateWrapperFromCache`,
/// instead of instantiating its template again.
pub fn clone_object<'s>(
  scope: &PinScope<'s, '_, ()>,
  object: Local<Object>,
) -> Local<'s, Object> {
  // SAFETY: the isolate, on its thread, and a handle of it; the copy is a
  // handle V8 makes in `scope`'s handle scope.
  unsafe {
    scope.cast_local(|sd| {
      v8__machopo__Object__Clone(sd.get_isolate_ptr(), &*object)
    })
  }
  .expect("V8 copies an object")
}

/// `clone_object` with no scope made, in a callback of V8's: the copy is
/// a handle of the callback's own handle scope.
///
/// # Safety
///
/// Called in a callback of V8's on `isolate`'s thread, `object` one of its
/// objects; the handle isn't used after the callback returns (`'s` is the
/// caller's to bound by it).
pub unsafe fn clone_object_in_callback<'s>(
  isolate: &Isolate,
  object: Local<Object>,
) -> Local<'s, Object> {
  // SAFETY: the isolate, on its thread, and a handle of it, per the
  // caller; V8 makes the copy's handle in its open handle scope.
  unsafe {
    Local::from_raw(v8__machopo__Object__Clone(isolate.as_real_ptr(), &*object))
  }
  .expect("V8 copies an object")
}

/// A getter's function template whose result V8 reads from `cache`, a
/// private property of the object the accessor is found on, once it has
/// one (`FunctionTemplate::NewWithCache`, as Blink's `[CachedAccessor]`):
/// V8's inline caches and optimizing compilers load the property as data,
/// calling `callback` only while there is none. The embedder sets the
/// property, and sets it again when the value changes. `callback` is V8's
/// own (as `FunctionTemplate::builder_raw`'s), given the info alone.
pub fn function_template_with_cache<'s>(
  scope: &PinScope<'s, '_, ()>,
  callback: FunctionCallback,
  cache: Local<Private>,
  signature: Option<Local<Signature>>,
  length: i32,
  side_effect_type: SideEffectType,
) -> Local<'s, FunctionTemplate> {
  // SAFETY: the isolate, on its thread, and handles of it; the template is
  // a handle V8 makes in `scope`'s handle scope.
  unsafe {
    scope.cast_local(|sd| {
      v8__machopo__FunctionTemplate__NewWithCache(
        sd.get_isolate_ptr(),
        callback,
        &*cache,
        signature.map_or(ptr::null(), |signature| &*signature),
        length,
        side_effect_type,
      )
    })
  }
  .expect("V8 makes a function template")
}

impl TracedSlot<Object> {
  /// Points the slot at `value`, droppable (`TracedReference::IsDroppable`,
  /// as Blink's main world wrapper): V8's scavenge may drop `value` if it
  /// is unmodified and nothing else holds it, and asks the isolate's
  /// [`RootsHandler`] to reset the slot. While V8 marks, it marks `value`
  /// at once.
  ///
  /// # Safety
  ///
  /// As [`TracedSlot::set`]: on the heap's thread, `isolate` that heap's (it
  /// takes the isolate, not a scope: no handle is made); the slot in its
  /// final place, never moved again.
  pub unsafe fn set_droppable(
    &self,
    isolate: &Isolate,
    value: Local<'_, Object>,
  ) {
    // SAFETY: as the caller promises; `value` a handle of `isolate`.
    unsafe {
      v8__machopo__TracedReference__SetDroppable(
        isolate.as_real_ptr(),
        self.raw(),
        &*value,
      );
    }
  }
}

/// A thread's marking of the references in the embedder heap's objects
/// into V8's worklists (`v8::machopo::TracedMarker`, cppgc's
/// `ConcurrentUnifiedHeapMarkingVisitor`): made while V8 runs a major GC's
/// marking, on any thread; published when dropped.
pub struct TracedMarker(*mut c_void);

// SAFETY: the C++ marker is made, used and deleted on one thread at a time,
// and holds V8's worklist of its own.
unsafe impl Send for TracedMarker {}

impl TracedMarker {
  /// # Safety
  ///
  /// V8 runs a major GC's marking of `isolate`, which goes on while the
  /// marker lives: the marker is dropped before the embedder marking says
  /// it is done.
  pub unsafe fn new(isolate: UnsafeRawIsolatePtr) -> Self {
    // SAFETY: as the caller promises.
    Self(unsafe { v8__machopo__TracedMarker__NEW(isolate.as_real_ptr()) })
  }

  /// Marks the value `slot` refers to, if any: V8 reads it atomically
  /// (`GetSlotThreadSafe`) as the heap's thread may write it.
  pub fn mark<T>(&mut self, slot: &TracedSlot<T>) {
    // SAFETY: a live marker, in the marking it was made in; a live slot.
    unsafe { v8__machopo__TracedMarker__Mark(self.0, slot.raw()) };
  }

  /// Publishes what this marker pushed, for V8's other threads.
  pub fn publish(&mut self) {
    // SAFETY: a live marker.
    unsafe { v8__machopo__TracedMarker__Publish(self.0) };
  }
}

impl Drop for TracedMarker {
  fn drop(&mut self) {
    // SAFETY: made by `new`, deleted once (publishing its worklist).
    unsafe { v8__machopo__TracedMarker__DELETE(self.0) };
  }
}

/// A droppable reference V8's scavenge asks the embedder to reset
/// (`const TracedReference<Value>&`, in `EmbedderRootsHandler::ResetRoot`).
#[repr(C)]
pub struct RootHandle(Opaque);

impl RootHandle {
  /// Resets `slot` if it is the reference this is, V8's node of it the
  /// same: whether it is.
  ///
  /// # Safety
  ///
  /// On the heap's thread, the slot's writer's; or in V8's parallel reset
  /// of this handle (`RootsHandler::try_reset_root`), on any of its
  /// threads: a slot reset is then this handle's, whose node V8 lets the
  /// thread free (each thread frees in the blocks it processes). Another
  /// slot is only read, and may be reset meanwhile by its own's thread.
  pub unsafe fn reset_if_same<T>(&self, slot: &TracedSlot<T>) -> bool {
    // SAFETY: as the caller promises; `self` is V8's, alive for the call.
    unsafe { v8__machopo__TracedReference__ResetIfSame(slot.raw(), self) }
  }
}

/// What resets the references to the wrappers V8's scavenge drops
/// (`v8::EmbedderRootsHandler`, Blink's `V8EmbedderRootsHandler`).
pub trait RootsHandler: Sync + 'static {
  /// V8 dropped an unmodified wrapper holding `object` (one of the tags),
  /// which `handle` refers to: on the isolate's thread, in its scavenge.
  fn reset_root(&self, object: NonNull<c_void>, handle: &RootHandle);

  /// As `reset_root`, but on any of V8's threads, in parallel, a handle
  /// each (`TryResetRoot`): whether the reference is reset; if not, V8
  /// calls `reset_root` for it on the isolate's thread.
  fn try_reset_root(
    &self,
    object: NonNull<c_void>,
    handle: &RootHandle,
  ) -> bool {
    let _ = (object, handle);
    false
  }
}

/// A roots handler set on an isolate ([`set_roots_handler`]): unset and
/// dropped when dropped.
pub struct RootsHandlerRegistration {
  isolate: *mut RealIsolate,
  glue: *mut c_void,
  handler: *mut c_void,
  drop_handler: unsafe fn(*mut c_void),
}

/// Sets `handler` as the isolate's roots handler, replacing V8's default
/// (which drops nothing of these).
///
/// # Safety
///
/// The registration is dropped on the isolate's thread, before the isolate
/// is.
pub unsafe fn set_roots_handler<H: RootsHandler>(
  isolate: &mut Isolate,
  handler: Box<H>,
) -> RootsHandlerRegistration {
  unsafe extern "C" fn reset_root<H: RootsHandler>(
    data: *mut c_void,
    object: *mut c_void,
    handle: *const RootHandle,
  ) {
    from_cxx(|| {
      if let Some(object) = NonNull::new(object) {
        // SAFETY: the registration's handler, alive while V8 calls; V8's
        // handle, alive for the call.
        unsafe { (*data.cast::<H>()).reset_root(object, &*handle) };
      }
    });
  }
  unsafe extern "C" fn try_reset_root<H: RootsHandler>(
    data: *mut c_void,
    object: *mut c_void,
    handle: *const RootHandle,
  ) -> bool {
    from_cxx(|| {
      // SAFETY: as `reset_root`'s; `H: Sync`, called from V8's threads.
      NonNull::new(object).is_some_and(|object| unsafe {
        (*data.cast::<H>()).try_reset_root(object, &*handle)
      })
    })
  }
  /// Drops the `Box<H>` at `handler`.
  unsafe fn drop_box<H>(handler: *mut c_void) {
    // SAFETY: as the caller promises: `Box::into_raw` of a `Box<H>`,
    // dropped once.
    drop(unsafe { Box::from_raw(handler.cast::<H>()) });
  }
  let handler = Box::into_raw(handler).cast::<c_void>();
  // SAFETY: the isolate, on its thread; `handler` lives until the glue's
  // object is unset and deleted.
  let glue = unsafe {
    v8__machopo__RootsHandler__NEW(
      isolate.as_real_ptr(),
      handler,
      reset_root::<H>,
      try_reset_root::<H>,
    )
  };
  RootsHandlerRegistration {
    isolate: isolate.as_real_ptr(),
    glue,
    handler,
    drop_handler: drop_box::<H>,
  }
}

impl Drop for RootsHandlerRegistration {
  fn drop(&mut self) {
    // SAFETY: on the isolate's thread, before it goes (as
    // `set_roots_handler`'s caller promised): V8 calls the handler only
    // there, in its scavenges, so none runs; unset, then deleted.
    unsafe {
      v8__machopo__RootsHandler__DELETE(self.isolate, self.glue);
      (self.drop_handler)(self.handler);
    }
  }
}

// --- Workers -----------------------------------------------------------------

/// A parallel job on V8's platform (`v8::JobTask`).
pub trait JobTask: Send + Sync + 'static {
  /// A worker's run (`JobTask::Run`): works until nothing is left to take,
  /// or `delegate.should_yield()`.
  fn run(&self, delegate: &JobDelegate);

  /// How many workers could work now, `worker_count` of them running it
  /// already (`GetMaxConcurrency`, under the job's lock).
  fn max_concurrency(&self, worker_count: usize) -> usize;
}

/// A run's `v8::JobDelegate`, valid during the run.
#[repr(C)]
pub struct JobDelegate(Opaque);

impl JobDelegate {
  /// The run should return soon: the job was cancelled, or the platform
  /// runs something more urgent.
  pub fn should_yield(&self) -> bool {
    // SAFETY: V8's delegate, during the run.
    unsafe {
      v8__machopo__JobDelegate__ShouldYield(ptr::from_ref(self).cast_mut())
    }
  }

  /// `max_concurrency` grew: more workers may help.
  pub fn notify_concurrency_increase(&self) {
    // SAFETY: as above.
    unsafe {
      v8__machopo__JobDelegate__NotifyConcurrencyIncrease(
        ptr::from_ref(self).cast_mut(),
      );
    }
  }
}

/// A posted job's `v8::JobHandle`: cancelled when dropped, which returns
/// once every run has (V8's `Cancel`).
pub struct JobHandle(NonNull<c_void>);

// SAFETY: V8's `JobHandle` may be used from any thread (its state is
// behind a lock); its owner deletes it once.
unsafe impl Send for JobHandle {}
// SAFETY: as above; `notify_concurrency_increase` is the only method of
// `&self`.
unsafe impl Sync for JobHandle {}

impl JobHandle {
  /// `max_concurrency` grew: more workers may help.
  pub fn notify_concurrency_increase(&self) {
    // SAFETY: a handle not cancelled yet: only its owner cancels it.
    unsafe {
      v8__machopo__JobHandle__NotifyConcurrencyIncrease(self.0.as_ptr())
    };
  }

  /// Stops the job: its runs see `should_yield`, no new one starts, and
  /// this returns once every run has.
  pub fn cancel(self) {
    drop(self);
  }
}

impl Drop for JobHandle {
  fn drop(&mut self) {
    // SAFETY: the handle, deleted once.
    unsafe { v8__machopo__JobHandle__Cancel(self.0.as_ptr()) };
  }
}

/// Posts `task` to V8's `platform`, to run on its workers while
/// `max_concurrency` asks for them (V8's `PostJob`), `user_blocking` if a
/// thread waits for it. V8 drops the task once it is done with it, which
/// may be after the handle is cancelled, on any thread.
///
/// # Safety
///
/// `platform` outlives the job (V8's platform lives as long as the
/// process, once initialized).
pub unsafe fn post_job(
  platform: &Platform,
  user_blocking: bool,
  task: Box<dyn JobTask>,
) -> JobHandle {
  /// # Safety
  ///
  /// `data` is `post_job`'s boxed task, not dropped yet.
  unsafe fn task_of<'a>(data: *mut c_void) -> &'a dyn JobTask {
    // SAFETY: as the caller promises.
    unsafe { &**data.cast::<Box<dyn JobTask>>() }
  }
  unsafe extern "C" fn run(data: *mut c_void, delegate: *mut JobDelegate) {
    // SAFETY: V8 calls with the task's data and the run's delegate.
    from_cxx(|| unsafe { task_of(data).run(&*delegate) });
  }
  unsafe extern "C" fn max_concurrency(
    data: *mut c_void,
    worker_count: usize,
  ) -> usize {
    // SAFETY: as `run`.
    from_cxx(|| unsafe { task_of(data) }.max_concurrency(worker_count))
  }
  unsafe extern "C" fn drop_task(data: *mut c_void) {
    // SAFETY: the task's box, dropped once, as V8 deletes the task.
    from_cxx(|| {
      drop(unsafe { Box::from_raw(data.cast::<Box<dyn JobTask>>()) })
    });
  }
  let fns = JobFns {
    run,
    max_concurrency,
    drop: drop_task,
  };
  let data = Box::into_raw(Box::new(task)).cast::<c_void>();
  // SAFETY: the platform outlives the job, as the caller promises; `data`
  // is owned by the task from here on; the glue copies `fns`.
  let handle = unsafe {
    v8__machopo__Platform__PostJob(
      platform,
      user_blocking,
      data,
      &raw const fns,
    )
  };
  JobHandle(NonNull::new(handle).expect("V8 posts the job"))
}

// --- Heap snapshots ----------------------------------------------------------

/// `v8::HeapProfiler::BuildEmbedderGraphCallback`.
type BuildEmbedderGraphFn =
  unsafe extern "C" fn(*mut RealIsolate, *mut RawEmbedderGraph, *mut c_void);

/// V8's `EmbedderGraph`.
#[repr(C)]
struct RawEmbedderGraph(Opaque);

/// V8's `EmbedderGraph::Node`.
#[repr(C)]
struct RawGraphNode(Opaque);

/// What builds the embedder's part of a heap snapshot (V8's
/// `BuildEmbedderGraphCallback`, Blink's `V8EmbedderGraphBuilder`): called
/// on the isolate's thread as V8 takes a snapshot, after its GC, while no
/// GC may run (it must start none: allocate nothing in V8's heap).
pub trait BuildEmbedderGraph: 'static {
  fn build(&self, isolate: &mut Isolate, graph: &mut EmbedderGraph<'_>);
}

/// A heap snapshot's graph of the embedder's objects and V8's values they
/// refer to (V8's `EmbedderGraph`), during the build: its nodes are valid
/// as long as it is, and `'g`, invariant and each build's own, keeps them
/// to it.
pub struct EmbedderGraph<'g> {
  raw: NonNull<RawEmbedderGraph>,
  _brand: PhantomData<Cell<&'g ()>>,
}

/// A node of an [`EmbedderGraph`]: an embedder's object, or one of V8's
/// values.
#[derive(Clone, Copy)]
pub struct GraphNode<'g> {
  raw: NonNull<RawGraphNode>,
  _brand: PhantomData<Cell<&'g ()>>,
}

/// Whether an object is part of the page (`EmbedderGraph::Node::
/// Detachedness`): DevTools' Memory panel marks the detached ones.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Detachedness {
  #[default]
  Unknown = 0,
  Attached = 1,
  Detached = 2,
}

/// An embedder's object, as a node of the graph holds it: V8 asks a node
/// these after the build returns, so they are copied in.
pub struct EmbedderNode<'a, 'g> {
  /// The snapshot's name for it (its class's).
  pub name: &'a str,
  /// Its own bytes.
  pub size: usize,
  /// Where it is, if it stays there: the same object keeps its snapshot
  /// id across snapshots (`GetAddress`).
  pub address: Option<NonNull<c_void>>,
  pub detachedness: Detachedness,
  /// Its wrapper's node (a [`EmbedderGraph::v8_node`]): the snapshot shows
  /// the two as one, named after this node (`WrapperNode`).
  pub wrapper: Option<GraphNode<'g>>,
  /// A root of the snapshot's graph (`IsRootNode`): shown as synthetic,
  /// what it refers to reachable from the snapshot's roots.
  pub is_root: bool,
}

impl<'g> EmbedderGraph<'g> {
  /// Adds an embedder's object (`AddNode`).
  pub fn add_node(&mut self, node: EmbedderNode<'_, 'g>) -> GraphNode<'g> {
    let wrapper = node
      .wrapper
      .map_or(ptr::null_mut(), |wrapper| wrapper.raw.as_ptr());
    let address = node
      .address
      .map_or(ptr::null(), |address| address.as_ptr().cast_const());
    // SAFETY: the graph, during its build; the glue copies the name; the
    // wrapper is a node of this graph (its brand).
    let raw = unsafe {
      v8__EmbedderGraph__AddNode(
        self.raw.as_ptr(),
        node.name.as_ptr().cast(),
        node.name.len(),
        node.size,
        address,
        node.detachedness as u8,
        wrapper,
        node.is_root,
      )
    };
    self.node(raw)
  }

  /// The node of one of V8's values (`V8Node`): its entry in the snapshot.
  /// A Smi has none, so edges to or from it are left out.
  pub fn v8_node(&mut self, value: Local<'_, Value>) -> GraphNode<'g> {
    // SAFETY: the graph, during its build; a live handle (V8's node holds
    // the value itself, which no GC moves before the snapshot is done).
    let raw = unsafe { v8__EmbedderGraph__V8Node(self.raw.as_ptr(), &*value) };
    self.node(raw)
  }

  /// A strong reference from `from` to `to` (`AddEdge`), named, or else
  /// numbered. V8 reads the name once the build is over, hence `'static`.
  pub fn add_edge(
    &mut self,
    from: GraphNode<'g>,
    to: GraphNode<'g>,
    name: Option<&'static CStr>,
  ) {
    self.edge(from, to, name, false);
  }

  /// A weak one (`AddWeakEdge`): it keeps nothing alive.
  pub fn add_weak_edge(
    &mut self,
    from: GraphNode<'g>,
    to: GraphNode<'g>,
    name: Option<&'static CStr>,
  ) {
    self.edge(from, to, name, true);
  }

  fn edge(
    &mut self,
    from: GraphNode<'g>,
    to: GraphNode<'g>,
    name: Option<&'static CStr>,
    weak: bool,
  ) {
    let name = name.map_or(ptr::null(), CStr::as_ptr);
    // SAFETY: the graph, during its build; both nodes are its (their
    // brand); the name outlives it.
    unsafe {
      v8__EmbedderGraph__AddEdge(
        self.raw.as_ptr(),
        from.raw.as_ptr(),
        to.raw.as_ptr(),
        name,
        weak,
      );
    }
  }

  fn node(&self, raw: *mut RawGraphNode) -> GraphNode<'g> {
    GraphNode {
      raw: NonNull::new(raw).expect("V8 adds the node"),
      _brand: PhantomData,
    }
  }
}

/// A builder added to an isolate's heap profiler
/// ([`add_build_embedder_graph_callback`]): removed and dropped when
/// dropped.
pub struct EmbedderGraphRegistration {
  isolate: *mut RealIsolate,
  callback: BuildEmbedderGraphFn,
  builder: *mut c_void,
  drop_builder: unsafe fn(*mut c_void),
}

/// Adds `builder` to the isolate's heap profiler: each heap snapshot from
/// now on calls it.
///
/// # Safety
///
/// The registration is dropped on the isolate's thread, before the isolate
/// is.
pub unsafe fn add_build_embedder_graph_callback<B: BuildEmbedderGraph>(
  isolate: &mut Isolate,
  builder: Box<B>,
) -> EmbedderGraphRegistration {
  unsafe extern "C" fn build<B: BuildEmbedderGraph>(
    isolate: *mut RealIsolate,
    graph: *mut RawEmbedderGraph,
    data: *mut c_void,
  ) {
    from_cxx(|| {
      // SAFETY: V8 calls on the isolate's thread, the one it passes.
      let mut isolate = unsafe { Isolate::from_raw_ptr(isolate) };
      // The graph V8 builds, alive for the call; a fresh brand.
      let mut graph = EmbedderGraph {
        raw: NonNull::new(graph).expect("V8 passes its graph"),
        _brand: PhantomData,
      };
      // SAFETY: the registration's builder, alive while it is registered.
      let builder = unsafe { &*data.cast::<B>() };
      builder.build(&mut isolate, &mut graph);
    });
  }
  /// Drops the `Box<B>` at `builder`.
  unsafe fn drop_box<B>(builder: *mut c_void) {
    // SAFETY: as the caller promises: `Box::into_raw` of a `Box<B>`,
    // dropped once.
    drop(unsafe { Box::from_raw(builder.cast::<B>()) });
  }
  let builder = Box::into_raw(builder).cast::<c_void>();
  let callback: BuildEmbedderGraphFn = build::<B>;
  // SAFETY: the isolate, on its thread; `builder` lives until the callback
  // is removed.
  unsafe {
    v8__HeapProfiler__AddBuildEmbedderGraphCallback(
      isolate.as_real_ptr(),
      callback,
      builder,
    );
  }
  EmbedderGraphRegistration {
    isolate: isolate.as_real_ptr(),
    callback,
    builder,
    drop_builder: drop_box::<B>,
  }
}

impl Drop for EmbedderGraphRegistration {
  fn drop(&mut self) {
    // SAFETY: on the isolate's thread, before it goes (as
    // `add_build_embedder_graph_callback`'s caller promised): V8 calls the
    // builder only there, while it takes a snapshot, so none runs; removed,
    // then dropped.
    unsafe {
      v8__HeapProfiler__RemoveBuildEmbedderGraphCallback(
        self.isolate,
        self.callback,
        self.builder,
      );
      (self.drop_builder)(self.builder);
    }
  }
}

/// machopo: what gives V8 the memory it needs in its sandbox
/// (`v8::Allocator`): every `ArrayBuffer`'s bytes, and a few arrays of V8's
/// own. V8's default is one lock for the process, held while it zeroes.
#[cfg(feature = "v8_enable_sandbox")]
#[repr(C)]
pub struct InSandboxAllocator {
  /// So many bytes, zeros if the second says so; null when there are none.
  pub allocate: extern "C" fn(length: usize, zeroed: bool) -> *mut c_void,
  /// Takes back what `allocate` gave, or null. V8 keeps a few of them in its
  /// heap, so with its sandbox's assumptions it may be any address.
  pub free: extern "C" fn(data: *mut c_void),
  /// Called when `allocate` gave null and V8 can't go on without.
  pub out_of_memory: extern "C" fn() -> !,
}

#[cfg(feature = "v8_enable_sandbox")]
unsafe extern "C" {
  fn v8__machopo__SetInSandboxAllocator(fns: InSandboxAllocator);
  fn v8__machopo__ReserveSandboxPages(size: usize, alignment: usize) -> usize;
  fn v8__machopo__CommitSandboxPages(at: usize, size: usize) -> bool;
  fn v8__machopo__DecommitSandboxPages(at: usize, size: usize) -> bool;
}

/// machopo: has V8 take its memory in its sandbox from `allocator`, every
/// `ArrayBuffer`'s too (`V8::SetInSandboxAllocator`).
///
/// # Safety
///
/// V8 is initialized, and no isolate was made yet. `allocate` gives memory in
/// the sandbox (`reserve_sandbox_pages`), aligned to 16 bytes at least, that
/// can be read and written and is nothing else's until `free` has it. V8 calls
/// all three on any thread, for as long as the process runs.
#[cfg(feature = "v8_enable_sandbox")]
pub unsafe fn set_in_sandbox_allocator(allocator: InSandboxAllocator) {
  // SAFETY: as the caller promises.
  unsafe { v8__machopo__SetInSandboxAllocator(allocator) }
}

/// machopo: reserves `size` bytes of addresses in V8's sandbox, for as long as
/// the process runs, that can't be read nor written until they are committed.
/// Both are multiples of 64 KiB, `alignment` a power of two; V8 is initialized.
/// `None` when the sandbox has no such room.
#[cfg(feature = "v8_enable_sandbox")]
pub fn reserve_sandbox_pages(
  size: usize,
  alignment: usize,
) -> Option<NonNull<c_void>> {
  assert!(size > 0 && size.is_multiple_of(1 << 16));
  assert!(alignment.is_power_of_two() && alignment >= 1 << 16);
  // SAFETY: V8's sandbox checks that it is initialized itself.
  let at = unsafe { v8__machopo__ReserveSandboxPages(size, alignment) };
  NonNull::new(at as *mut c_void)
}

/// machopo: makes reserved pages memory, zeros when they were not; `false`
/// when the system has none.
///
/// # Safety
///
/// `at` and `size` are whole 64 KiB pages in what `reserve_sandbox_pages`
/// gave.
#[cfg(feature = "v8_enable_sandbox")]
#[must_use]
pub unsafe fn commit_sandbox_pages(at: NonNull<c_void>, size: usize) -> bool {
  // SAFETY: as the caller promises.
  unsafe { v8__machopo__CommitSandboxPages(at.addr().get(), size) }
}

/// machopo: gives committed pages' memory back to the system; they stay
/// reserved. `false` when it can't: they are as they were.
///
/// # Safety
///
/// As `commit_sandbox_pages`, and nothing uses the memory anymore.
#[cfg(feature = "v8_enable_sandbox")]
#[must_use]
pub unsafe fn decommit_sandbox_pages(at: NonNull<c_void>, size: usize) -> bool {
  // SAFETY: as the caller promises.
  unsafe { v8__machopo__DecommitSandboxPages(at.addr().get(), size) }
}
