"""Generate a small Saturn test image from original SH-2 instructions."""
import struct
from pathlib import Path

def record(extent, length, name, directory=False):
    n = (34+len(name)) & ~1
    r = bytearray(n)
    r[0] = n
    for at, value in ((2,extent),(10,length)):
        struct.pack_into('<I',r,at,value)
        struct.pack_into('>I',r,at+4,value)
    r[25] = 2 if directory else 0
    r[28] = r[31] = 1
    r[32] = len(name)
    r[33:33+len(name)] = name
    return r

def make(words, literals=()):
    image = bytearray(64*2048)
    def put(pos,b):
        image[pos:pos+len(b)] = b
    put(0,b' '*224)
    put(0,b'SEGA SEGASATURN ')
    put(32,b'LOCAL-001 V1.00020260101CD-1/1  J')
    put(80,b'J')
    put(96,b'Raster test')
    put(224,struct.pack('>6I',4096,0,0x060ff000,0x060fe000,0x06004000,2048))
    put(0xe00,struct.pack('>4HI',0xd001,0x402b,9,9,0x06004000))
    root = record(18,2048,b'\0',True)
    put(16*2048,b'\1CD001\1')
    put(16*2048+156,root)
    put(17*2048,b'\xffCD001\1')
    put(18*2048,root+record(18,2048,b'\1',True)+record(19,2048,b'MAIN.BIN;1'))
    put(19*2048,struct.pack('>'+str(len(words))+'H',*words))
    if literals:
        put(19*2048+64,struct.pack('>'+str(len(literals))+'I',*literals))
    return image

if __name__=='__main__':
    d = Path('build/fixtures')
    d.mkdir(parents=True,exist_ok=True)
    demo = make([
        0xd20f, 0xe000, 0x2201,         # disable NBG0
        0xd30f, 0xd40f, 0x2342,         # per-line back screen
        0xd50f, 0xd610, 0xe000,         # VRAM, count=224
        0x2501, 0x7502, 0x7021,         # store color, advance
        0x4610, 0x8bfa,                 # dt r6 / bf
        0xe1f9, 0x7104, 0x6013, 0x301c, # r0=-6
        0x3018, 0x201a, 0x201b, 0x2019, # r0=-3
        0xaffe, 0x7101                  # bra self / add #1,r1
    ], [0x25f80020,0x25f800ac,0x80004000,0x25e08000,224])
    (d/'raster.iso').write_bytes(demo)
    (d/'rewrite.iso').write_bytes(make([
        0xd10f,0xd210,0x2121,0x0009,0xe001,0xaffe,9
    ],[0x06004008,0xe02a]))
    raw = b''.join(b'\0'+b'\xff'*10+b'\0'*4+b'\1'+demo[i:i+2048]+bytes(288)
                   for i in range(0,len(demo),2048))
    (d/'raster.bin').write_bytes(raw)
    (d/'raster.cue').write_text('FILE "raster.bin" BINARY\n TRACK 01 MODE1/2352\n INDEX 01 00:00:00\n')
    pal = demo.copy()
    pal[64] = ord('E')
    (d/'pal.iso').write_bytes(pal)
    # DMAC channel 0. Copy 16 longwords between distinct work RAM areas.
    # Read the last one after enabling the bus-holding transfer.
    dma=make([
        0xd10f,0xd210,0x2122, # SAR0 = source
        0xd310,0x1131,        # DAR0 = destination
        0xe410,0x1142,        # TCR0 = 16
        0xd50f,0x1153,        # CHCR0 = 0x5a11
        0xe601,0x116c,        # DMAOR = 1
        0x503f,0xaffe,9       # R0 = @(60,R3)
    ], [0xffffff80,0x06004080,0x06004100,0x5a11])
    struct.pack_into('>I',dma,19*2048+0xbc,0x19761231)
    (d/'dma.iso').write_bytes(dma)
    # Program the HLE slave vector, then issue SSHON through SMPC COMREG.
    # The slave writes to shared work RAM and the master waits for the value.
    dual=make([
        0xd10f,0xd210,0x2122,
        0xd310,0xe402,0x2340,
        0xd50f,0x6052,0x882a,0x8bfc,0xaffe,9
    ],[0x06000250,0x06004080,0x2010001f,0x06004100])
    struct.pack_into('>5H',dual,19*2048+128,0xd102,0xe02a,0x2102,0xaffe,9)
    struct.pack_into('>I',dual,19*2048+140,0x06004100)
    (d/'dual.iso').write_bytes(dual)
