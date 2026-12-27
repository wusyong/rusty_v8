// machopo: where V8 keeps what Rust reads in place, as V8's own inline
// functions do (`src/machopo.rs`, `src/function.rs`, `src/isolate.rs`).
// bindgen gives these to Rust (`binding.hpp`), so an upgrade of V8 that moves
// one moves Rust with it, on each platform, or doesn't compile.

#ifndef MACHOPO_LAYOUT_H_
#define MACHOPO_LAYOUT_H_

#include <stddef.h>
#include <stdint.h>

#include <v8-internal.h>

// From V8's public headers.

static constexpr size_t v8__machopo__kIsolateEmbedderDataOffset =
    v8::internal::Internals::kIsolateEmbedderDataOffset;

#ifdef V8_COMPRESS_POINTERS
static constexpr size_t v8__machopo__kHeapObjectTag =
    v8::internal::kHeapObjectTag;
static constexpr size_t v8__machopo__kCageAlignment =
    v8::internal::kPtrComprCageBaseAlignment;
static constexpr uint32_t v8__machopo__kSmiShift =
    v8::internal::kSmiTagSize + v8::internal::kSmiShiftSize;
static constexpr uint32_t v8__machopo__kSmiValueSize =
    v8::internal::kSmiValueSize;

// A map's instance type, and the types of API wrappers, which hold a
// `CppHeapPointerHandle` after their header.
static constexpr size_t v8__machopo__kMapInstanceTypeOffset =
    v8::internal::Internals::kMapInstanceTypeOffset;
static constexpr size_t v8__machopo__kJSObjectHeaderSize =
    v8::internal::Internals::kJSObjectHeaderSize;
static constexpr uint16_t v8__machopo__kJSSpecialApiObjectType =
    v8::internal::Internals::kJSSpecialApiObjectType;
static constexpr uint16_t v8__machopo__kFirstJSApiObjectType =
    v8::internal::Internals::kFirstJSApiObjectType;
static constexpr uint16_t v8__machopo__kLastJSApiObjectType =
    v8::internal::Internals::kLastJSApiObjectType;

// The isolate's `CppHeapPointerTable`, a handle's index in it, and an
// entry's tag and payload.
static constexpr size_t v8__machopo__kIsolateCppHeapPointerTableOffset =
    v8::internal::Internals::kIsolateCppHeapPointerTableOffset;
static constexpr uint32_t v8__machopo__kCppHeapPointerIndexShift =
    v8::internal::kCppHeapPointerIndexShift;
static constexpr uint32_t v8__machopo__kCppHeapPointerTagShift =
    v8::internal::kCppHeapPointerTagShift;
static constexpr uint32_t v8__machopo__kCppHeapPointerPayloadShift =
    v8::internal::kCppHeapPointerPayloadShift;

// A string's types, and its header's size (its characters, or a thin
// string's forward, follow it).
static constexpr uint16_t v8__machopo__kFirstNonstringType =
    v8::internal::Internals::kFirstNonstringType;
static constexpr uint16_t v8__machopo__kStringRepresentationAndEncodingMask =
    v8::internal::Internals::kStringRepresentationAndEncodingMask;
static constexpr size_t v8__machopo__kStringHeaderSize =
    v8::internal::Internals::kStringResourceOffset;

// The static roots a callback returns.
static constexpr size_t v8__machopo__kUndefinedValue =
    v8::internal::Internals::StaticReadOnlyRoot::kUndefinedValue;
static constexpr size_t v8__machopo__kNullValue =
    v8::internal::Internals::StaticReadOnlyRoot::kNullValue;
static constexpr size_t v8__machopo__kTrueValue =
    v8::internal::Internals::StaticReadOnlyRoot::kTrueValue;
static constexpr size_t v8__machopo__kFalseValue =
    v8::internal::Internals::StaticReadOnlyRoot::kFalseValue;
static constexpr size_t v8__machopo__kEmptyString =
    v8::internal::Internals::StaticReadOnlyRoot::kEmptyString;
#endif  // V8_COMPRESS_POINTERS

// What only V8's internal headers say, or its public ones keep private:
// bindgen isn't given those, so the values are written here, and
// `binding.cc` asserts that each is V8's.

// A function callback's frame (`FunctionCallbackInfo`'s slots).
static constexpr ptrdiff_t v8__machopo__kArgcIndex = 0;
static constexpr ptrdiff_t v8__machopo__kIsolateIndex = 5;
static constexpr ptrdiff_t v8__machopo__kReturnValueIndex = 6;
static constexpr ptrdiff_t v8__machopo__kReceiverIndex = 9;
static constexpr ptrdiff_t v8__machopo__kFirstJSArgumentIndex = 10;

#ifdef V8_COMPRESS_POINTERS
// A name's hash field, and a string's length.
static constexpr size_t v8__machopo__kNameHashOffset = 4;
static constexpr uint32_t v8__machopo__kHashNotComputedMask = 1;
static constexpr size_t v8__machopo__kStringLengthOffset = 8;
// Bits of a string's instance type.
static constexpr uint16_t v8__machopo__kIsNotInternalizedMask = 1 << 6;
static constexpr uint16_t v8__machopo__kStringRepresentationMask = 0x7;
static constexpr uint16_t v8__machopo__kSeqOneByteStringTag = 0x8;
static constexpr uint16_t v8__machopo__kThinStringTag = 0x5;
#endif  // V8_COMPRESS_POINTERS

#endif  // MACHOPO_LAYOUT_H_
