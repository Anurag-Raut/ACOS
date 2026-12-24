# W-PLAIN-CRASH: SIGSEGV at 0x70473c98 in Plain 3.3.25

## Summary

| Item | Result |
|---|---|
| Root cause | A code generator defect of stock x86_64 `dex2oat64`. It breaks 72 jumps in our full AOT boot image |
| New or old | Old. v0.9.0, v0.9.1 and v0.10.0 have the same 72 broken jumps |
| Fix | `crates/acos-art/src/oat_repair.rs` repairs the jumps after each boot image build |
| Plain | 200 of 200 starts work. Before: about 4 of 100 starts crashed on `v0110/integration`, and 6 of 100 on v0.10.0 |
| Regression test | `crates/acos-art/tests/varhandle_gc.rs` crashes without the repair and passes with it |
| Emulator or phone | Not affected in the stock image (see below) |

## Root cause

- `0x70473c98` is the `Class` object of `java.lang.invoke.ByteArrayViewVarHandle`. `0x70039300` (`rdi`) is not an `ArtMethod`. It is the `long[]` `VarHandle` of `AtomicLongArray`.
- The registers match `AtomicLongArray.lazySet(i, i)`: `rsi` is the array holder, `rax` is the `long[]`, and `rdx` = `rcx` = index = value.
- The AOT code of that method has `jmp 0x70473c98` at `0x737b8d25`. This is the return jump of the read barrier slow path. The correct target is `0x737b8c9f`.
- AOSP `CodeGeneratorX86_64::LoadClassRootForIntrinsic` binds a boot image type patch but emits no `leal` instruction. The linker then writes the class address into the last 4 bytes of the instruction before it. That instruction is the return jump.
- The source has the defect in `android-14.0.0_r1`, `android-14.0.0_r75`, `android-15.0.0_r1` and `main` (read on 2026-12-24). The arm64 source emits the load.
- The path runs only when the concurrent GC marks and the array object is gray at that moment. For this reason the crash is rare. The missing netty native methods and `getifaddrs` are not related.
- A scan of all oat files of the image finds 73 references to the class address. One is a correct `lea`. The other 72 are broken jumps, all in `boot.oat` and all with the same shape.

## Fix

- `boot_image::build_to` calls `oat_repair::repair_dir` after `dex2oat64`.
- Each broken jump goes back to the instruction after the single branch that enters the slow path. If there is not exactly one such branch, the image build fails.
- The type check that follows uses a register that was never loaded. It becomes a jump to the ART runtime path, which handles all `VarHandle` types.
- 430 bytes of `boot.oat` change. The file size does not change.
- `IMAGE_FORMAT_VERSION` is 2, so each cached image is built again one time.
- `tools/fetch/art-sysroot.sh` builds the LZ4 `bootimg` again when it does not have format 2.

## Emulator and phone

The stock API 34 `boot.oat` has `compiler-filter = speed-profile`. Its `AtomicLongArray` methods have no AOT code (`oatdump`: `size=0`), and it has none of the broken jumps. The JIT uses the other branch of the function, which is correct. A user of the stock emulator does not see this crash. We did not run Plain on an emulator. An x86_64 device whose boot image profile contains these methods would have the defect.

## Tests

| Check | Result |
|---|---|
| Plain, 200 starts with the fix | 200 work, 0 crashes |
| `varhandle_gc` with the repair call removed | fails, `fault addr 0x702a4c98` (same class, random image base) |
| `varhandle_gc` with the fix | pass (5 guest runs) |
| Same guest program on the old image | 5 of 5 runs crash in about 0.2 s |
| `oat_repair` unit tests | 4 of 4 |
| `boot_image` unit tests | 16 of 16 |
| Counter, 40 pairs, old first: median time / peak memory | 147.5 ms / 46.5 MiB old, 150.0 ms / 47.0 MiB new |
| Counter, 60 pairs, new first: median time / peak memory | 176.5 ms / 44.5 MiB old, 177.0 ms / 42.5 MiB new |

The counter differences are noise: the mean time is 0.7 ms higher in the first set and 2.6 ms lower in the second set. Both arms were slower in the second set. The repair runs only when a boot image is built.

## Remains

- An existing sysroot keeps a broken LZ4 `bootimg` until `tools/fetch/art-sysroot.sh` runs again. ACOS uses that image only with `ACOS_ART_BOOT_IMAGE=lz4` or as the fallback after a failed build.
- An installed v0.10.0 keeps the defect until it is updated.
- Start 59 of the v0.10.0 run failed with `Failed to initialize display event receiver. status=-9`. This is a different failure. It did not occur in the 200 starts here, and we did not examine it.
- Report the defect to AOSP. This was not done.
