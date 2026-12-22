//! A hook's way in and out on Win64, which gives each argument the next place,
//! whatever its kind: the first four in `rcx`, `rdx`, `r8` and `r9` or in
//! `xmm0` to `xmm3`, the rest on the stack above 32 bytes of home space. A
//! detour that is one Rust function cannot take both kinds in a place, so
//! [`enter`] reads every place into a [`Call`] and [`forward`] puts them back,
//! each with unwind info, since Discord's Rust unwinds through them.
//!
//! [`Call::x`] holds the eight places, the first four from the integer
//! registers, and [`Call::d`] the four float registers.

use super::Call;

unsafe extern "C-unwind" {
   /// The SVG painter alone takes a second argument, the address of place nine.
   #[link_name = "sunbird_elements_enter"]
   pub fn enter();
   #[link_name = "sunbird_elements_forward"]
   fn sunbird_elements_forward(
      target: unsafe extern "C" fn(),
      call: &Call,
      svg_ninth: *const usize,
   ) -> usize;
}

/// Calls `target` with the places of `call`.
///
/// # Safety
/// `target` takes what `call` holds in at most eight places, or is the
/// nine-place SVG painter with a live final argument at `svg_ninth`.
pub unsafe fn forward(
   target: unsafe extern "C" fn(),
   call: &Call,
   svg_ninth: *const usize,
) -> usize {
   // SAFETY: forwarded from the caller.
   unsafe { sunbird_elements_forward(target, call, svg_ninth) }
}

const _: () = {
   assert!(std::mem::offset_of!(Call, d) == 0x40);
   assert!(std::mem::size_of::<Call>() == 0x60);
};

// `Call` is `#[repr(C)]`: `x` at 0, `d` at 0x40. A caller's place `n` is at
// `rsp + 8 + 8 * n` on entry, under the return address.
std::arch::global_asm!(
   ".text",
   ".globl sunbird_elements_enter",
   ".def sunbird_elements_enter; .scl 2; .type 32; .endef",
   ".p2align 4",
   ".seh_proc sunbird_elements_enter",
   "sunbird_elements_enter:",
   // Home space, then the `Call`, keeping `rsp` 16-byte aligned for the call.
   "sub rsp, 0x88",
   ".seh_stackalloc 0x88",
   ".seh_endprologue",
   "mov [rsp + 0x20], rcx",
   "mov [rsp + 0x28], rdx",
   "mov [rsp + 0x30], r8",
   "mov [rsp + 0x38], r9",
   "mov rcx, [rsp + 0xB0]",
   "mov [rsp + 0x40], rcx",
   "mov rcx, [rsp + 0xB8]",
   "mov [rsp + 0x48], rcx",
   "mov rcx, [rsp + 0xC0]",
   "mov [rsp + 0x50], rcx",
   "mov rcx, [rsp + 0xC8]",
   "mov [rsp + 0x58], rcx",
   "movsd qword ptr [rsp + 0x60], xmm0",
   "movsd qword ptr [rsp + 0x68], xmm1",
   "movsd qword ptr [rsp + 0x70], xmm2",
   "movsd qword ptr [rsp + 0x78], xmm3",
   "lea rcx, [rsp + 0x20]",
   // Pass only the address. Ordinary calls have no ninth slot to read.
   "lea rdx, [rsp + 0xD0]",
   "call rax",
   "add rsp, 0x88",
   "ret",
   ".seh_endproc",
   "",
   ".globl sunbird_elements_forward",
   ".def sunbird_elements_forward; .scl 2; .type 32; .endef",
   ".p2align 4",
   ".seh_proc sunbird_elements_forward",
   "sunbird_elements_forward:",
   // The optional ninth place fits in the final alignment word.
   "sub rsp, 0x48",
   ".seh_stackalloc 0x48",
   ".seh_endprologue",
   "mov rax, rcx",
   "test r8, r8",
   "jz 2f",
   "mov rcx, [r8]",
   "mov [rsp + 0x40], rcx",
   "2:",
   "mov rcx, [rdx + 0x20]",
   "mov [rsp + 0x20], rcx",
   "mov rcx, [rdx + 0x28]",
   "mov [rsp + 0x28], rcx",
   "mov rcx, [rdx + 0x30]",
   "mov [rsp + 0x30], rcx",
   "mov rcx, [rdx + 0x38]",
   "mov [rsp + 0x38], rcx",
   "movsd xmm0, qword ptr [rdx + 0x40]",
   "movsd xmm1, qword ptr [rdx + 0x48]",
   "movsd xmm2, qword ptr [rdx + 0x50]",
   "movsd xmm3, qword ptr [rdx + 0x58]",
   "mov rcx, [rdx]",
   "mov r8, [rdx + 0x10]",
   "mov r9, [rdx + 0x18]",
   "mov rdx, [rdx + 0x08]",
   "call rax",
   "add rsp, 0x48",
   "ret",
   ".seh_endproc",
);

#[test]
fn svg_preserves_the_ninth_place_alongside_the_registers() {
   const CALL: Call = Call {
      x: [1, 2, 3, 4, 5, 6, 7, 8],
      d: [0.5, 1.5, 2.5, 3.5],
   };
   unsafe fn receive(call: Call, slot: *const usize) -> usize {
      assert_eq!(call, CALL);
      // SAFETY: the test passes the ninth word below.
      unsafe { slot.read() }
   }
   let receiver = hook!("test SVG", receive, slot);
   let ninth = usize::MAX;
   // SAFETY: the receiver reads only the registers and the live ninth word.
   let answer = unsafe { forward(receiver.detour, &CALL, &raw const ninth) };
   assert_eq!(answer, ninth);
}
