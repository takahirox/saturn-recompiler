"""Build a local display, pad and PCM diagnostic from original instructions."""
from pathlib import Path
import struct
import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "tests"))
from disc import make, record

words, literals = [], []
def load(reg, value):
    disp = 128 + len(literals) - len(words)//2 - 1
    assert 0 <= disp < 256
    words.append(0xd000 | reg << 8 | disp)
    literals.append(value)

def store(addr, value, width=2):
    load(1, addr)
    load(2, value)
    words.append(0x2120 + {1:0, 2:1, 4:2}[width])

store(0x25f80000, 0x8000)
store(0x25f80020, 0)
store(0x25f800ac, 0x4000, 4)
# Install a stationary 68000 task and a looping test signal on SCSP.
for off,v in [(0,0x4000),(4,0x100),(256,0x60fe0000)]:
    store(0x25a00000+off,v,4)
store(0x2010001f,6,1)
for i in range(8):
    store(0x25a04000+4*i,0x04000400 if i<4 else 0xfc00fc00,4)
for off,v in [(0x400,0x20f),(2,0x4000),(6,16),(8,31),(12,256),
              (16,0x6800),(22,0xe000),(0,0x1820)]:
    store(0x25b00000+off,v)
# Poll the digital pad. Start switches the screen from blue to red.
load(1,0x2010001f)
load(2,0x20100025)
load(3,0x25e08000)
load(4,0x7c00)
load(5,0x001f)
words.extend([0xe610,0x2160,0x6020,0xc808,0x8901,0xa001,0x2341,0x2351,0xaff7,9])
assert len(words)<256
image=make(words)
pos=19*2048+512
image[pos:pos+4*len(literals)]=struct.pack(">"+str(len(literals))+"I",*literals)
offset=18*2048
while image[offset]:
    offset+=image[offset]
entry=record(20,512,b"DRV.TSK;1")
image[offset:offset+len(entry)]=entry
struct.pack_into(">II",image,20*2048,0x4000,0x100)
struct.pack_into(">H",image,20*2048+256,0x60fe)
out=Path("build/aot")
out.mkdir(parents=True,exist_ok=True)
(out/"pad-signal.iso").write_bytes(image)
