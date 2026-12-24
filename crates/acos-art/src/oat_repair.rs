//! Repairs a code generator defect of stock x86_64 `dex2oat64` in a boot image.
//!
//! `CodeGeneratorX86_64::LoadClassRootForIntrinsic` records a link-time patch for
//! a boot image but emits no instruction. In the slow path of a primitive
//! `VarHandle` access, the linker then writes the relative address of the
//! `ByteArrayViewVarHandle` class over the 4 bytes before the missing load. Those
//! bytes are the return jump of a read barrier slow path:
//!
//! ```text
//!   jne  slow                    ; the holder is gray, the GC marks now
//! back:
//!   ...
//! slow:
//!   call *%gs:ReadBarrierMark
//!   jmp  back                    ; the linker writes a class address here
//!   cmp  (varhandle), temp       ; temp was never loaded
//!   jne  runtime
//! ```
//!
//! A thread that takes this path jumps to the class object and gets SIGSEGV. The
//! defect is in AOSP from Android 14 to `main`. The profile-compiled stock boot
//! image and JIT code do not contain it; a full AOT boot image does.

use crate::{Error, Result};
use std::fs;
use std::path::Path;

const CALL_LEN: usize = 8;
const JCC_LEN: usize = 6;
/// The farthest a slow path is searched back for the branch that enters it.
const MAX_METHOD_SPAN: usize = 64 * 1024;

fn rel32(code: &[u8], at: usize) -> i64 {
    i64::from(i32::from_le_bytes([
        code[at],
        code[at + 1],
        code[at + 2],
        code[at + 3],
    ]))
}

pub struct RepairReport {
    pub repaired: usize,
    pub unrepaired: usize,
}

/// Repair every defective slow path in one oat file.
///
/// A jump is defective when its target is outside the oat file, because compiled
/// code never jumps directly into another file. The correct target is the
/// instruction after the single conditional branch that enters the slow path. The
/// compare with the unloaded register becomes an unconditional jump to the
/// runtime path, which handles every `VarHandle` type. A defective slow path
/// without a single entry branch is an error, and the caller must not use the
/// image. A call-shaped sequence with an outside jump and a different pattern
/// increments `unrepaired`. Method metadata can follow a call that does not
/// return, so the type check after the jump is a part of the match.
fn repair(code: &mut [u8]) -> Result<RepairReport> {
    let mut repaired = 0;
    let mut unrepaired = 0;
    let mut call = 0;
    while call + CALL_LEN + 5 + 9 <= code.len() {
        let is_call = code[call..].starts_with(&[0x65, 0xff, 0x14, 0x25])
            && code[call + 6..call + CALL_LEN + 1] == [0, 0, 0xe9];
        if !is_call {
            call += 1;
            continue;
        }
        let disp = call + CALL_LEN + 1;
        let next = disp + 4;
        let compare = next + usize::from(code[next] & 0xf0 == 0x40);
        let branch = compare + 2;
        let target = next as i64 + rel32(code, disp);
        let jumps_outside = !(0..code.len() as i64).contains(&target);
        if code[compare] != 0x3b
            || code[branch..branch + 2] != [0x0f, 0x85]
            || !jumps_outside
        {
            if jumps_outside {
                unrepaired += 1;
            }
            call += 1;
            continue;
        }
        let entries: Vec<usize> = (call.saturating_sub(MAX_METHOD_SPAN)
            ..call.saturating_sub(JCC_LEN - 1))
            .filter(|&at| {
                code[at] == 0x0f
                    && code[at + 1] & 0xf0 == 0x80
                    && (at + JCC_LEN) as i64 + rel32(code, at + 2) == call as i64
            })
            .collect();
        let &[entry] = entries.as_slice() else {
            return Err(Error::Layout(format!(
                "oat repair: the slow path at file offset 0x{call:x} has {} entry branches, \
                 expected 1",
                entries.len()
            )));
        };
        let back = (entry + JCC_LEN) as i64 - next as i64;
        code[disp..next].copy_from_slice(&(back as i32).to_le_bytes());
        code[branch..branch + 2].copy_from_slice(&[0x90, 0xe9]);
        repaired += 1;
        call = branch;
    }
    Ok(RepairReport {
        repaired,
        unrepaired,
    })
}

/// [`repair`] for every `.oat` file of a boot image directory.
pub fn repair_dir(dir: &Path) -> Result<RepairReport> {
    let mut total = RepairReport {
        repaired: 0,
        unrepaired: 0,
    };
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "oat") {
            let mut code = fs::read(&path)?;
            let report = repair(&mut code)?;
            if report.repaired > 0 {
                fs::write(&path, &code)?;
                total.repaired += report.repaired;
            }
            total.unrepaired += report.unrepaired;
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `jne slow; ret; slow: call; jmp <target>; cmp (%rdi),%r8d; jne runtime`.
    fn method(jump: i32) -> Vec<u8> {
        let mut code = vec![0x90; 16];
        code.extend([0x0f, 0x85, 1, 0, 0, 0, 0xc3]);
        code.extend([0x65, 0xff, 0x14, 0x25, 0x00, 0x06, 0x00, 0x00, 0xe9]);
        code.extend(jump.to_le_bytes());
        code.extend([0x44, 0x3b, 0x07, 0x0f, 0x85, 0x3e, 0, 0, 0]);
        code.extend([0x90; 16]);
        code
    }

    #[test]
    fn a_jump_out_of_the_file_returns_after_the_entry_branch() {
        let mut code = method(-0x0334_5096);
        let report = repair(&mut code).unwrap();
        assert_eq!((report.repaired, report.unrepaired), (1, 0));
        let next = 16 + 7 + CALL_LEN + 5;
        assert_eq!(next as i64 + rel32(&code, next - 4), 16 + JCC_LEN as i64);
        assert_eq!(code[next + 3..next + 9], [0x90, 0xe9, 0x3e, 0, 0, 0]);
        let report = repair(&mut code).unwrap();
        assert_eq!((report.repaired, report.unrepaired), (0, 0));
    }

    #[test]
    fn correct_code_does_not_change() {
        let good = method(-14);
        let mut code = good.clone();
        let report = repair(&mut code).unwrap();
        assert_eq!((report.repaired, report.unrepaired), (0, 0));
        assert_eq!(code, good);
    }

    #[test]
    fn a_slow_path_without_an_entry_branch_is_an_error() {
        let mut code = method(-0x0334_5096);
        code[16] = 0x90;
        assert!(repair(&mut code).is_err());
    }

    #[test]
    fn data_after_a_call_that_does_not_return_does_not_change() {
        let mut code = method(-0x0334_5096);
        code[16 + 7 + CALL_LEN + 5 + 1] = 0x89;
        let data = code.clone();
        let report = repair(&mut code).unwrap();
        assert_eq!((report.repaired, report.unrepaired), (0, 1));
        assert_eq!(code, data);
    }

    #[test]
    fn an_in_file_jump_with_another_pattern_is_not_reported() {
        let mut code = method(-14);
        code[16 + 7 + CALL_LEN + 5 + 1] = 0x89;
        let data = code.clone();
        let report = repair(&mut code).unwrap();
        assert_eq!((report.repaired, report.unrepaired), (0, 0));
        assert_eq!(code, data);
    }
}
