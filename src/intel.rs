//! Programs for Intel. Normally QEMU runs them, with intel=fex FEX does, it is faster (see guest/modules/geckon_x86.c).

use std::{ffi::c_void, ptr};

use crate::home::Home;

#[repr(C)]
struct Exit {
    reason: u32,
    syndrome: u64, // addresses follow, they are not needed here
}

#[link(name = "Hypervisor", kind = "framework")]
unsafe extern "C" {
    fn hv_vm_create(config: *mut c_void) -> i32;
    fn hv_vm_destroy() -> i32;
    fn hv_vm_map(address: *mut c_void, guest: u64, size: usize, flags: u64) -> i32;
    fn hv_vcpu_create(vcpu: *mut u64, exit: *mut *const Exit, config: *mut c_void) -> i32;
    fn hv_vcpu_destroy(vcpu: u64) -> i32;
    fn hv_vcpu_run(vcpu: u64) -> i32;
    fn hv_vcpu_set_reg(vcpu: u64, register: u32, value: u64) -> i32;
    fn hv_vcpu_get_reg(vcpu: u64, register: u32, value: *mut u64) -> i32;
}

const X1: u32 = 1;
const PC: u32 = 31;
const CPSR: u32 = 34;

/// What to add to the kernel command line if FEX is chosen. When nobody can keep
/// the order of writes, FEX is slower and has no ready code, so then QEMU stays.
pub fn options(home: &Home) -> &'static str {
    let chosen = home.setting("intel").is_some_and(|value| value == "fex");
    if chosen && keeps_order() { " geckon.intel=fex" } else { "" }
}

/// Whether the processor keeps the memory order of Intel when Linux asks for it. macOS itself promises that
/// (HV_SYS_REG_ACTLR_EL1, since version 15). But if some chip does not let Linux ask, it would be stopped right at the
/// start, so a virtual machine of five instructions asks first.
fn keeps_order() -> bool {
    const PAGE: usize = 16 << 10;
    const AT: u64 = 0x10000;
    const ORDER: u64 = 1 << 1;
    // mov x0, #2; msr actlr_el1, x0; isb; mrs x1, actlr_el1; hvc #0
    const CODE: [u32; 5] = [0xd280_0040, 0xd518_1020, 0xd503_3fdf, 0xd538_1021, 0xd400_0002];
    let (mut vcpu, mut exit, mut value) = (0, ptr::null(), 0);
    // SAFETY: the virtual machine here is for one call and one page. The page is ours and is removed
    // after hv_vm_destroy, when nobody can look into it. macOS fills `exit` in hv_vcpu_create, and
    // we read it only after a successful hv_vcpu_run and before hv_vcpu_destroy.
    unsafe {
        if hv_vm_create(ptr::null_mut()) != 0 {
            return false;
        }
        let page = libc::mmap(ptr::null_mut(), PAGE, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0);
        let mut kept = false;
        if page != libc::MAP_FAILED {
            page.cast::<[u32; 5]>().write(CODE);
            if hv_vm_map(page, AT, PAGE, 0b101) == 0 && hv_vcpu_create(&mut vcpu, &mut exit, ptr::null_mut()) == 0 {
                hv_vcpu_set_reg(vcpu, PC, AT);
                hv_vcpu_set_reg(vcpu, CPSR, 0x3c5); // EL1, interrupts are masked
                let ran = hv_vcpu_run(vcpu) == 0 && hv_vcpu_get_reg(vcpu, X1, &mut value) == 0;
                // Class 0x16: it has come as far as hvc. 0x18 would be a refusal at msr.
                kept = ran && (*exit).reason == 1 && (*exit).syndrome >> 26 == 0x16 && value & ORDER != 0;
                hv_vcpu_destroy(vcpu);
            }
        }
        hv_vm_destroy();
        libc::munmap(page, PAGE);
        kept
    }
}
