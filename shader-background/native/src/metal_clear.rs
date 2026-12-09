//! Finds what makes GPUI's Metal renderer clear a window to opaque black, over
//! the index Sunbird built (see `Api::index`).
//!
//! `MetalRenderer` picks its clear's alpha from an `opaque` field of its own,
//! `if self.opaque { 1.0 } else { 0.0 }`, whatever its layer says. So for the
//! background under GPUI's layer to show, that field has to be unset, which
//! the draw callback does with the renderer Sunbird passes it. It checks the
//! renderer's `layer` first, to unset it only in the windows that draw over a
//! background.

use phoenix_hook::arm64::Insn;
use phoenix_sigs::{
   Found,
   index::{
      Index,
      Isa,
      Native,
      Op,
      Reg,
      Step,
   },
   locate::mana_theme::scene_draw,
};

/// Where `MetalRenderer` keeps what the draw callback reads and writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct MetalClear {
   /// Byte offset of its `layer`, the `CAMetalLayer` it draws into, null
   /// when it draws headless.
   pub layer:  usize,
   /// Byte offset of its `opaque` bool, which picks the clear's alpha.
   pub opaque: usize,
}

/// `fmov d<n>, #1.0`, without its register.
const FMOV_ONE: u32 = 0x1E6E_1000;
/// `fcsel d<d>, d<n>, d<m>, <cond>`, without its registers and condition.
const FCSEL_DOUBLE: u32 = 0x1E60_0C00;
const EQ: u32 = 0;
const NE: u32 = 1;
/// How many instructions after the test the clear's alpha is picked within.
const PICK_WITHIN: usize = 6;
/// `sp` as a base register.
const SP: Reg = 31;

/// Locates [`MetalClear`] in macOS Discord's code.
pub fn locate_metal_clear(ix: &Index<'_>) -> Found<MetalClear> {
   if !matches!(ix.isa, Isa::Aarch64) {
      return Err("Metal backgrounds need Discord's arm64 macOS build".to_owned());
   }
   let draw = ix.func(scene_draw(ix)?.draw)?;
   let layer = layer_offset(&draw.steps())?;
   // `draw` encodes the frame in a function of its own, which clears.
   let mut funcs = vec![draw.start];
   for callee in draw.calls() {
      funcs.push(callee);
      funcs.extend(ix.func(callee).map(|func| func.calls()).unwrap_or_default());
   }
   funcs.sort_unstable();
   funcs.dedup();
   let mut found = funcs
      .into_iter()
      .filter_map(|start| ix.func(start).ok())
      .flat_map(|func| opaque_offsets(&func.steps()))
      .collect::<Vec<_>>();
   found.sort_unstable();
   found.dedup();
   match found.as_slice() {
      [opaque] => {
         Ok(MetalClear {
            layer,
            opaque: *opaque,
         })
      },
      _ => {
         Err(format!(
            "the renderer's clear tests {} different fields",
            found.len()
         ))
      },
   }
}

/// The registers holding the function's first argument, the renderer, before
/// each step: `x0` until overwritten, and what `mov` copies it into. A
/// callee-saved copy keeps it through calls and through early returns that
/// restore the caller's value from the stack, since the scan reads straight
/// through those.
fn renderer_regs(steps: &[Step]) -> Vec<u32> {
   /// `x19` to `x28`.
   const SAVED: u32 = 0x1FF8_0000;
   let (mut temp, mut saved) = (1_u32, 0_u32);
   steps
      .iter()
      .map(|step| {
         let before = temp | saved;
         let copied = match step.native {
            Native::Arm64(Insn::MovReg { rd, rm, wide: true }) if before & bit(rm) != 0 => bit(rd),
            _ => 0,
         };
         let restores = matches!(
            step.op,
            Op::Load { base: SP, .. } | Op::LoadPair { base: SP, .. }
         );
         temp &= !step.writes;
         if !restores {
            saved &= !step.writes;
         }
         temp |= copied & !SAVED;
         saved |= copied & SAVED;
         before
      })
      .collect()
}

const fn bit(reg: Reg) -> u32 {
   if reg < 31 { 1 << reg } else { 0 }
}

/// The offset `draw` reads the layer from: its first 8-byte load from the
/// renderer, tested for null right after, as `match &self.layer` does before
/// it says it draws headless.
fn layer_offset(steps: &[Step]) -> Found<usize> {
   let held = renderer_regs(steps);
   steps
      .windows(2)
      .zip(&held)
      .find_map(|(pair, &regs)| {
         match (pair[0].native, pair[1].native) {
            (
               Native::Arm64(Insn::Load {
                  rt,
                  rn,
                  offset,
                  size: 8,
               }),
               Native::Arm64(Insn::Cbz {
                  rt: tested,
                  nonzero: false,
                  ..
               }),
            ) if regs & bit(rn) != 0 && tested == rt => Some(offset),
            _ => None,
         }
      })
      .ok_or_else(|| "the renderer's draw never reads its layer".to_owned())
}

/// The offsets of the renderer bytes `steps` turn into a clear alpha: a
/// byte loaded from the renderer, compared with 0, and a `fcsel` right after
/// picking 1.0 when it is set.
fn opaque_offsets(steps: &[Step]) -> Vec<usize> {
   let held = renderer_regs(steps);
   let mut found = Vec::new();
   for (at, step) in steps.iter().enumerate() {
      let Native::Arm64(Insn::Load {
         rt,
         rn,
         offset,
         size: 1,
      }) = step.native
      else {
         continue;
      };
      if held[at] & bit(rn) == 0 {
         continue;
      }
      let compared = steps.get(at + 1).is_some_and(
         |next| matches!(next.native, Native::Arm64(Insn::CmpImm { rn, imm: 0, .. }) if rn == rt),
      );
      let after = steps.get(at + 2..).unwrap_or_default();
      if compared && picks_one_when_set(&steps[at.saturating_sub(PICK_WITHIN)..at], after) {
         found.push(offset);
      }
   }
   found
}

/// Whether a `fcsel` in the first steps of `after` picks a register `fmov`
/// set to 1.0 (in `before` or on the way) when the tested byte is set.
fn picks_one_when_set(before: &[Step], after: &[Step]) -> bool {
   let word = |step: &Step| {
      match step.native {
         Native::Arm64(Insn::Other(word)) => Some(word),
         _ => None,
      }
   };
   let mut ones = 0_u32;
   for step in before {
      if let Some(word) = word(step)
         && word & !0x1F == FMOV_ONE
      {
         ones |= 1 << (word & 0x1F);
      }
   }
   for step in after.iter().take(PICK_WITHIN) {
      let Some(word) = word(step) else {
         continue;
      };
      if word & !0x1F == FMOV_ONE {
         ones |= 1 << (word & 0x1F);
         continue;
      }
      if word & 0xFFE0_0C00 != FCSEL_DOUBLE {
         continue;
      }
      // `fcsel d, n, m, cond` gives n when cond holds, else m.
      let (n, m) = ((word >> 5) & 0x1F, (word >> 16) & 0x1F);
      return match (word >> 12) & 0xF {
         NE => ones & 1 << n != 0,
         EQ => ones & 1 << m != 0,
         _ => false,
      };
   }
   false
}

/// [`locate_metal_clear`] for the running Discord, saved by Sunbird per
/// build, so only the first start on a build locates over the index it
/// lends.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub fn found() -> Found<MetalClear> {
   crate::cached("metal_clear", || {
      use phoenix_hook::image::Image;

      let exe = std::env::current_exe()
         .and_then(std::fs::canonicalize)
         .map_err(|err| format!("Discord's executable has no path: {err}"))?;
      // SAFETY: dyld keeps Discord's executable mapped for the life of the
      // process.
      let images = unsafe { Image::loaded() };
      let image = images
         .into_iter()
         .find(|image| std::fs::canonicalize(&image.path).is_ok_and(|path| path == exe))
         .ok_or("Discord's executable isn't among the loaded images")?;
      let parts = crate::index_parts().ok_or("Sunbird couldn't index Discord's code")?;
      // SAFETY: Sunbird lent `parts` from its index of this image, and keeps
      // them for the life of the process.
      let index = unsafe { Index::from_parts(&image, Isa::HOST, parts) }?;
      locate_metal_clear(&index)
   })
}

#[cfg(test)]
mod tests {
   use super::*;

   fn step(insn: Insn, writes: u32) -> Step {
      Step {
         at: 0,
         len: 4,
         op: Op::Other,
         writeback: None,
         writes,
         native: Native::Arm64(insn),
      }
   }

   fn other(word: u32) -> Step {
      step(Insn::Other(word), 0)
   }

   fn mov(rd: Reg, rm: Reg) -> Step {
      step(Insn::MovReg { rd, rm, wide: true }, bit(rd))
   }

   fn load(rt: Reg, rn: Reg, offset: usize, size: usize) -> Step {
      step(
         Insn::Load {
            rt,
            rn,
            offset,
            size,
         },
         bit(rt),
      )
   }

   fn cmp_zero(rn: Reg) -> Step {
      step(
         Insn::CmpImm {
            rn,
            imm: 0,
            wide: false,
         },
         0,
      )
   }

   /// `draw_primitives_to_texture`'s clear in build 2498: the renderer moved
   /// to x21, then `alpha = if self.opaque { 1.0 } else { 0.0 }`.
   fn clear_2498() -> Vec<Step> {
      vec![
         mov(21, 0),
         load(3, 0, 0x9D9, 1),
         load(8, 21, 0x9DB, 1),
         cmp_zero(8),
         other(0x6F00_E400),
         other(0x1E6E_1001),
         other(0x1E60_1C20),
      ]
   }

   #[test]
   fn finds_the_opaque_flag_of_2498() {
      assert_eq!(opaque_offsets(&clear_2498()), [0x9DB]);
   }

   #[test]
   fn an_inverted_test_picks_the_other_operand() {
      let mut steps = clear_2498();
      // `fcsel d0, d0, d1, eq`: 0.0 when the byte is clear, 1.0 when set.
      steps[6] = other(0x1E61_0C00);
      assert_eq!(opaque_offsets(&steps), [0x9DB]);
   }

   #[test]
   fn a_byte_picking_zero_when_set_is_not_it() {
      let mut steps = clear_2498();
      // `fcsel d0, d0, d1, ne`: 0.0 when set.
      steps[6] = other(0x1E61_1C00);
      assert!(opaque_offsets(&steps).is_empty());
   }

   #[test]
   fn a_byte_of_another_object_is_not_it() {
      let mut steps = clear_2498();
      // x21 now holds something else than the renderer.
      steps.insert(1, load(21, 21, 0x10, 8));
      assert!(opaque_offsets(&steps).is_empty());
   }

   #[test]
   fn an_early_return_keeps_the_renderer() {
      let mut steps = clear_2498();
      // `ldp x22, x21, [sp, #96]` on a return path the scan reads through.
      let mut restore = step(Insn::Other(0xA946_57F6), bit(22) | bit(21));
      restore.op = Op::LoadPair {
         regs:   [22, 21],
         base:   SP,
         offset: 96,
         size:   8,
      };
      steps.insert(2, restore);
      assert_eq!(opaque_offsets(&steps), [0x9DB]);
   }

   #[test]
   fn finds_the_layer_draw_tests_for_null() {
      let steps = [
         mov(20, 0),
         load(0, 0, 0x9D0, 8),
         step(
            Insn::Cbz {
               rt:      0,
               nonzero: false,
               target:  0x1000,
            },
            0,
         ),
      ];
      assert_eq!(layer_offset(&steps), Ok(0x9D0));
   }
}

/// The locator on a Discord executable from disk:
/// `DISCORD_MACOS=<path to Contents/MacOS/Discord> cargo test --release --
/// --ignored`.
#[cfg(test)]
mod check {
   use super::*;

   #[test]
   #[ignore = "needs macOS Discord's executable in DISCORD_MACOS"]
   fn locates_on_discord() {
      let path = std::env::var("DISCORD_MACOS").expect("DISCORD_MACOS names Discord's executable");
      let data = std::fs::read(&path).expect("reading DISCORD_MACOS");
      let file =
         phoenix_sigs::file::BinaryFile::parse(&path, &data).expect("parsing DISCORD_MACOS");
      let index = Index::new(file.image(), Isa::Aarch64);
      let found = locate_metal_clear(&index).expect("metal_clear");
      eprintln!("{found:x?}");
   }
}
