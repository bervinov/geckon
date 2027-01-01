// Turns any Mac into a smaller one (M1): 36 address bits in the virtual machine, that is 64 GB for everything.
//   clang -dynamiclib -framework Hypervisor -o m1.dylib tests/m1.c
//   DYLD_INSERT_LIBRARIES=$PWD/m1.dylib geckon start
#include <Hypervisor/Hypervisor.h>
#include <stdio.h>

static hv_return_t get_max(uint32_t *bits) {
    *bits = 36;
    return HV_SUCCESS;
}

static hv_return_t set(hv_vm_config_t config, uint32_t bits) {
    fprintf(stderr, "m1: the virtual machine asks for %u bits\n", bits);
    return bits > 36 ? HV_UNSUPPORTED : hv_vm_config_set_ipa_size(config, bits);
}

__attribute__((used, section("__DATA,__interpose"))) static struct { const void *ours, *theirs; } table[] = {
    {get_max, hv_vm_config_get_max_ipa_size},
    {set, hv_vm_config_set_ipa_size},
};
