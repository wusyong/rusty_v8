# rusty_v8 (machopo's fork)

| | |
| --- | --- |
| Upstream | https://github.com/denoland/rusty_v8 (remote `upstream`; fetch only, its push URL is disabled) |
| Fork | https://github.com/wusyong/rusty_v8 (remote `origin`) |
| Branch | `machopo`, from upstream's tag `v158.1.0` (`f7258fb7`), with V8 16.0 (Chrome 160) in place of its 15.8 |
| License | MIT (`LICENSE`); V8 and the other submodules under their own licenses |
| Used by | machopo's `bindings`, by git, with `v8_enable_sandbox`; machopo links the prebuilt library this fork's `machopo-release` workflow attaches to its GitHub Releases |

## Why a fork

- **A V8 of machopo's choosing**: the branch of a Chrome release, taken from
  Chromium (machopo's V8 fork, https://github.com/wusyong/v8, whose
  `README.machopo.md` has the reasons), with its security fixes as they come.
  Upstream follows Deno's V8 fork, a version at a time.
- **Pointer compression on every platform**: only then does V8 check the
  `Object::wrap` tag on `unwrap`. Upstream's prebuilt libraries with it
  exist for macOS and Linux x86-64 only.
- **Patches**: the embedder heap that V8 marks with its own, API upstream
  doesn't bind, and what V8's header inlines read without a C++ call.
  machopo's `crates/bindings/soundness.md` relies on some (its last section
  lists those that are candidates to send upstream).
- **Tools the prebuilt can't give**: TSan, cppgc's marking verifier and
  debug builds with `DCHECK`s.

## Releases

machopo doesn't build V8 itself: it downloads the prebuilt library from this
fork's GitHub Releases. Building from source is for working on the fork;
machopo's `python3 scripts/ci.py v8` does it and says how to link the result.

`.github/workflows/machopo-release.yml` runs when a `machopo-v*` tag is pushed. It
builds V8 from source with `v8_enable_sandbox` and attaches the
static library (gzipped) and the generated binding to that tag's release,
under the names `build.rs` looks up:

| Target | Profiles |
| --- | --- |
| `x86_64-pc-windows-msvc` | release (`build.rs` never uses a debug V8 on Windows) |
| `aarch64-apple-darwin` | release, debug |
| `x86_64-unknown-linux-gnu` | release, debug |

machopo points `RUSTY_V8_MIRROR` at
`https://github.com/wusyong/rusty_v8/releases/download` (its
`.cargo/config.toml`) and depends on this fork by git, at a crate commit
(below), which names the release it goes with: the Rust side and the
library must come from the same commit, or the fork's own C functions
don't link.

Tags are `machopo-v<V8's version>-<n>`, e.g. `machopo-v16.0.141.32-1`, with `n`
counting the fork's releases of that V8 (until 15.2 they had the `v8`
crate's version, `machopo-v152.2.0-37`). To release:

1. Commit to `machopo` and push it (the V8 fork's branch first).
2. `git tag machopo-v<version>-<n>` and push the tag.
3. Wait for the workflow (a few hours for a new V8; Windows is the
   slowest), which ends with the release's crate commit, then move
   machopo's `v8` `rev` to it.

The workflow compiles V8 through sccache and keeps the cache between runs
(`actions/cache`, one per target and profile, keyed by the submodules and
the glue): a release that doesn't move the `v8` submodule recompiles
little besides the glue, while a new V8 compiles nearly everything again.
GitHub keeps 10 GB of caches per repository and drops the least recently
used beyond that.

Running the workflow by hand (`workflow_dispatch`) builds without
releasing; the files are kept as the run's artifacts.

### Crate commits

Cargo checks out every submodule of a git dependency, and V8's and
Chromium's are gigabytes a build with the prebuilt V8 doesn't read. So
machopo pins a commit of the `machopo-crate` branch instead of
`machopo`'s: `machopo/make_crate.py` makes one of a `machopo` commit with
the commit's own files (not its submodules, `.github/` or
`.gitmodules`), the V8 sources machopo's `bindings` build script checks
(`machopo/crate-v8-files.txt`), and `machopo-prebuilt-tag`, the release
whose prebuilt V8 it goes with, which `build.rs` reads when
`RUSTY_V8_MIRROR_TAG` isn't set. Each follows the branch's last commit
(the branch's history isn't `machopo`'s), and is tagged
`machopo-crate-<the machopo commit, 12 digits>`.

`.github/workflows/machopo-crate.yml` makes the commit, builds the crate
against the release's prebuilt V8, and pushes the branch and the tag.
`machopo-release.yml` runs it after a release, for the release's commit.
A later commit that changes only what the prebuilt V8 doesn't hold (the
Rust, the docs, the CI, `machopo/`) goes with the last release: run
`machopo-crate.yml` by hand with the commit and that release's tag; the
script refuses a commit that changes more, unless told why the library
stays the same anyway (`--prebuilt-unchanged`, the workflow's
`prebuilt-unchanged`: for a change checked by hand, as `links` in
`Cargo.toml`), which the commit's message keeps. Then move machopo's `v8`
`rev` (its `Cargo.toml`) to the crate commit. A file machopo's
`bindings` starts reading from V8 goes into `crate-v8-files.txt` first,
in a new crate commit. The script's tests:
`python3 machopo/make_crate_test.py`.

## Local modifications

Each is one commit on upstream's tag, in this order. Code changes are
marked with `machopo:` comments, which say more. Those marked **C++** are in
the prebuilt library: a change to one needs a release.

### What V8 is and how it is built

- **V8 16.0, from Chromium** (**C++**): the `v8` submodule is machopo's V8
  fork, `build` Chromium's own instead of Deno's copy, and every submodule
  is at the commit V8's `DEPS` names. The glue is adapted to what 16.0
  changed (`src/binding.cc`; `RegExp::exec` gives a `Value`, `null` when
  nothing matches). In place of Deno's changes to `build`, `build.rs`
  writes the two files gclient would (`machopo/gclient_files.py`) and runs
  ninja without Cargo's `TARGET`.
- **Build settings** (**C++**; `.gn`, `build.rs`):
  - only what the library depends on is loaded (`root_patterns`);
  - no PartitionAlloc, whose shim replaces the process's malloc (and
    clashes with the UCRT's on Windows);
  - Chromium's sysroot on Linux, so that the library links with glibc 2.31
    and later, whatever machine built it;
  - V8's own SHA-256 instead of BoringSSL's, whose names are aws-lc's;
  - no debug information;
  - V8's defaults, Chrome's, for what upstream sets for Deno and Node:
    promise hooks in JavaScript, internal fields in each promise,
    `ArrayBuffer` and view, pages a `fork()` doesn't copy, and
    thread-locals a shared library can link
    (`v8_monolithic_for_shared_library`). The two tests of promise hooks are
    `#[ignore]`d;
  - bindgen uses the libclang V8's `DEPS` names, so none needs installing.
    `Cargo.lock` has bindgen 0.72.1: on Windows 0.72.0 left out the
    namespace of `RustObj`'s base, and the crate didn't compile.
- **Releases and crate commits** (`.github/workflows/machopo-*.yml`,
  `machopo/`, `build.rs`, `Cargo.toml`): see "Releases". `links = "v8"` in
  `Cargo.toml` gives dependents the crate's directory (`DEP_V8_ROOT`), where
  machopo's `bindings` reads V8's sources.
- **What the library leaves out on macOS is linked** (`build.rs`): the
  system's libc++abi, which Chromium's libc++ is built over there, and
  clang's runtime, which V8's code for SME2 calls. Upstream's `build.rs`
  names neither.
- **No warnings under machopo's Rust** (`src/isolate.rs`, `tests/build.rs`):
  machopo builds this crate with its own toolchain, newer than
  `rust-toolchain.toml`'s.

### Fixes

- **New objects are initialized in the constructor** (**C++**;
  `src/support.h`, `src/binding.cc`, `src/cppgc.rs`): `RustObj`'s
  constructor writes the value and the `dynamic` pointer
  (`init_rust_obj::<T>`). Upstream writes them after allocation returns,
  after cppgc's "fully constructed" release store, so a concurrent marker
  could read them without synchronizing. machopo's `bindings` build script
  checks that this is still in place.
- **A traced reference sound under concurrent marking**
  (`src/cppgc/slot.rs`): `v8::cppgc::TracedSlot`, next to upstream's
  `TracedReference`, which is unchanged. It is aligned to its size and
  writes through `&self` with raw pointers, so tracing it from a marker
  thread while the heap's thread writes it is not a Rust aliasing
  violation.
- **A `Weak` dropped as its isolate goes keeps its data** (`src/handle.rs`):
  with its handle still registered, or its second pass pending, V8's
  teardown calls back with the `WeakData` that `Drop` had freed. It is
  leaked in the first case and freed by the second pass in the other. Not
  reported upstream. machopo's `bindings` test `isolate_teardown` crashes
  without the first; the second has no test of its own (machopo's GC fuzzer
  found it).
- **A `ValueSerializer` delegate that refused by throwing isn't asked
  again** (**C++**; `src/binding.cc`): upstream turns a `None` into V8's
  own delegate's answer, which throws a second time. Not reported upstream.

### V8's API that upstream doesn't bind

- **`Object::is_wrapping`** (**C++**): whether an API wrapper wraps
  anything, whatever the tag; `unwrap` sees only its own tag's.
- **Perfetto, and a trace of the process** (**C++**; `.gn`,
  `src/machopo_trace.{cc,rs}`, four submodules): V8's trace events go through
  Perfetto's client library as in Chrome; without it nearly all of them
  compile to nothing. `v8::machopo_trace` starts one session that streams into
  a file (by its path, or already open, for a renderer that is in its
  sandbox by then), and writes the embedder's own spans and User Timing's
  marks and measures, as Chrome's trace has them. Started before V8's
  platform.
- **Templates** (**C++**): `FunctionTemplate::set_accept_any_receiver`
  (members check their receiver's origin, as Blink's),
  `ObjectTemplate::mark_as_undetectable` (`document.all`) and
  `set_call_as_function_handler_raw`.
- **Realms** (**C++**): `Isolate::set_is_js_api_wrapper_native_error_callback`
  (`Error.isError` of a `DOMException`) and `get_incumbent_context` (a
  message's `source` and origin).
- **Access checks** (**C++**): `set_access_check_callback_and_handler` and
  `set_failed_access_check_callback_function`, for the cross-origin
  `Window` and `Location`, and `GetIsolate` for `Local<Object>`, so that
  the refused access's callback, given only the object, opens a scope.
- **Remote contexts** (**C++**): `Context::new_remote` and
  `new_remote_instance`, for the window and `Location` of a frame in
  another process. The glue clears what a global proxy handed to
  `new_remote` wrapped, which V8 leaves.
- **`SharedArrayBuffer` per context** (**C++**):
  `set_shared_array_buffer_constructor_enabled_callback` and
  `install_conditional_features`.
- **Resizable `ArrayBuffer`s** (**C++**): `max_byte_length` of a buffer of
  either kind; `copy_contents` takes a `size_t`, as V8 does.
- **V8's memory in its sandbox** (**C++**; `src/machopo.rs`,
  `set_in_sandbox_allocator`; `V8::SetInSandboxAllocator`): machopo's own
  allocator gives every `ArrayBuffer`'s bytes, as V8's is one lock for the
  process. With it, the sandbox's pages: reserved, committed and given back
  (`reserve_sandbox_pages`; `VirtualAddressSpace`).
- **The inspector** (**C++**; `src/inspector.rs`, `src/exception.rs`): the
  clock, `exception_revoked`, a message's script id, a context's origin,
  `reset_context_group`, the stack as script runs with its async chain
  (`capture_stack_trace`, `build_inspector_object`), and a session's state,
  for one that goes on in another isolate.
- **The priority of V8's tasks** (**C++**; `src/platform.rs`):
  `PlatformImpl::post_prioritized_task` tells the embedder the
  `TaskPriority` of the task runner V8 posted to. Its default hands the
  task to upstream's four methods.
- **GC for a test with no stack scan** (**C++**):
  `request_garbage_collection_for_testing_with_stack_state`.

### The embedder's heap

- **An embedder heap marked with V8's** (**C++**; `src/machopo.rs`,
  `src/cppgc/slot.rs`): the C functions for the V8 fork's `v8-machopo.h` and
  their Rust, `v8::machopo`: `EmbedderMarking`, `wrap` and `unwrap` with the
  tags `0x4000..=0x4fff`, `TracedSlot::set_droppable` with a
  `RootsHandler` (it resets the reference with the node V8 passes, not one to
  an equal object: which object to look in is said in V8's heap),
  `TracedMarker`, `report_embedder_used_size`, `post_job`,
  `clone_object`, `function_template_with_cache` (`[CachedAccessor]`). Thin:
  machopo's `bindings` builds the heap's rules on them. Only with pointer
  compression.
- **Its objects in heap snapshots** (**C++**; `src/machopo.rs`): V8's
  `EmbedderGraph` (`add_build_embedder_graph_callback`).

### What V8's header inlines

- **Read in place, with no call into C++** (`src/machopo_layout.h`,
  `src/function.rs`, `src/isolate.rs`, `src/handle.rs`, `src/machopo.rs`): a
  callback's isolate, receiver, arguments and return value
  (`ReturnValue::set_global`, `set_weak`, `set_traced` too), the isolate's
  data slots, an API wrapper's object (`unwrap`; `unwrap_receiver` for a
  receiver its signature checked), a one-byte
  string's characters, whether a value is a string or a Smi, and an
  internalized string's hash.
  Where V8 keeps each comes from V8: `machopo_layout.h` takes what its public
  headers say through bindgen, and what they don't is written there, with a
  `static_assert` in `binding.cc` that it is V8's (**C++**). Debug builds
  also make V8's own call and compare.
- **A context's slots only if they are there** (`src/context.rs`,
  `src/isolate.rs`): V8's heap says which annex is a context's. With V8's
  sandbox it may be written to say one freed with its context, so the isolate
  keeps the addresses of those alive, and another is none.
- **Strings converted from a copy** (`src/string.rs`, `src/machopo.rs`):
  `String::to_rust_string_lossy` copies the characters out of V8's heap, each
  read once, and converts the copy. Upstream's sizes its output from the
  characters and reads them again to write it; with V8's sandbox they may be
  written in between, and the output, outside of the sandbox, be written past
  its end. `to_rust_cow_lossy`, `write_utf8_into` and `ValueView`'s own are
  upstream's still: machopo doesn't call them.
- **Callbacks with no scope** (`src/context.rs`, `src/cppgc/slot.rs`,
  `src/function.rs`, `src/handle.rs`, `src/machopo.rs`, `src/object.rs`,
  `src/string.rs`): `*_in_callback` versions of what machopo's DOM members
  need, whose handles are V8's callback's own handle scope's, and the
  isolate from a callback's info alone.

## Layout and setup

This directory sits next to machopo, at `../third_party/rusty_v8` from machopo's
root. Building from source needs its submodules:

```sh
git submodule update --init --recursive --depth 1
python3 build/linux/sysroot_scripts/install-sysroot.py --arch=amd64   # Linux, once
```

`tools/win` is left out by the upstream configuration; a Windows build from
source has to fetch it by hand, and the Windows SDK that
`build/vs_toolchain.py` names (`machopo-release.yml` does both).

## Updating

**To the newest fixes of the same V8 branch** (monthly):

1. In the V8 fork, rebase `machopo` onto the branch (its `README.machopo.md`).
2. Here, point the `v8` submodule at it, and the others at what its `DEPS`
   names now: `python3 tools/update_deps.py`.
3. Build (`python3 scripts/ci.py v8` in machopo), run this fork's tests
   (`V8_FROM_SOURCE=1 cargo test --features v8_enable_sandbox`,
   with `--release` and without) and machopo's against it, then release. With
   a debug V8, run `isolate_drop_order` on its own (`-- --skip`): it leaves an
   isolate behind, which V8's check of the snapshot tests' snapshots objects
   to. With any, `slots`' `clear_all_context_slots` too: while it makes a
   snapshot, isolates made at the same time find V8's read-only heap
   unfinished, and V8 now and then ends the process. Upstream's CI runs each
   test in a process of its own.

**To another Chrome release's branch**: the same, with `git fetch upstream`
first and `machopo` rebased onto upstream's newest tag, whose V8 may be older
than the branch: the glue has to be adapted to the rest. What the compiler
doesn't say is what the Rust writes itself of V8's enums and structs: read
`git diff <old> <new> -- include` for them. Then recheck the assumptions in
machopo's `crates/bindings/soundness.md`.

Tag the old tip before pushing a rebased branch (`machopo-<version>`): machopo's
older commits pin crate commits made of it.
