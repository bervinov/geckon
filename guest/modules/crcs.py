# Checksums of the symbols of the ready kernel, without them it does not accept our drivers.
# crcs.py Image System.map > Module.symvers
import struct, sys
image = open(sys.argv[1], 'rb').read()
at = {name: int(where, 16) for where, _, name in (line.split() for line in open(sys.argv[2]))}
crcs = at['__start___kcrctab'] - at['_text']
for name, where in at.items():
    if name.startswith('__ksymtab_'):
        crc, = struct.unpack_from('<I', image, crcs + (where - at['__start___ksymtab']) // 12 * 4)
        print(f'0x{crc:08x}\t{name[10:]}\tvmlinux\tEXPORT_SYMBOL_GPL\t')
