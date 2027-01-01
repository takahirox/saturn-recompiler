"""Create a reproducible, self-authored benchmark with a known final state."""
import sys,struct
from pathlib import Path
sys.path.insert(0,str(Path(__file__).resolve().parents[2]/"tests"))
from disc import make, record
root=Path("build/aot")
root.mkdir(parents=True,exist_ok=True)
def build(n,words,values):
 b=make(words,values)
 for i,x in [(80,64),(120,1),(124,1),(128,2048)]:
  fmt='I' if i==80 else 'H'
  at=16*2048+i
  struct.pack_into('<'+fmt,b,at,x)
  struct.pack_into('>'+fmt,b,at+struct.calcsize(fmt),x)
 b[0xe20:0xe2c]=b[0xe00:0xe0c]
 (root/(n+'.iso')).write_bytes(b)
build("sum",[
 0xd10f,0xd210,0xd310,0xe400,
 0x341c,0x4110,0x8bfc, # R4 += R1, decrement R1 and repeat
 0x2242,0x2341,0xaffe,0x0009 # write sum to work RAM, then idle
 ],[500000,0x06004100,0x06004104])
build("colors",[
 0xd10f,0xd210,0x2122,0xd310,0xd410,0xd511,0xd611,
 0x2342,0x7304,0x2352,0x7304,0x4610,0x8bf9,0xd70f,0xd80f,0x6229,0x2721,0xe000,0x2801,0xaffe,9
 ],[0x25f800ac,0x80004000,0x25e08000,0x001f001f,0x7c007c00,56,0x25f80000,0x25f80020])


# The taken branch enters a suffix after the delay slot. The last part
# provides separate load and store entry points for the slice tests.
build("chain", [
 0xe003,0x7002,0x7004,0x7008,0xa001,0x7001,
 0x7002,0x7004,0x7008,0x7010,0x2102,0xaffe,9,
 0x2100,0x2101,0x2102,0x6210,0x6311,0x6412,0xaffe,9,
 # Disabling this call produces a variant with 17 possible entries.
 *([9]*15),0x400b,9,
],[])
build("branch", [
 0xe000,0xe1ff,0x0018,0x301e,  # addc 0 + (-1) + 1 = 0, carry
 0x0229,0x8d01,0x7003,0x7040,  # flag in R2, bt/s skips +64, executes +3
 0x302c,0xaffe,9
],[])
# Independently authored 68000 task in the ISO root. The test host copies it
# to the sound bus and switches sound on through the normal SMPC register.
b=make([0xaffe,9])
off=18*2048
while b[off]:
 off+=b[off]
entry=record(20,512,b"DRV.TSK;1")
b[off:off+len(entry)]=entry
struct.pack_into(">II",b,20*2048,0x4000,0x100)
# MOVEQ #37,D0 / ADDQ.L #5,D0 / MOVE.L D0,$180 / BRA.S idle
struct.pack_into(">6H",b,20*2048+256,0x7025,0x5a80,0x23c0,0,0x180,0x4e71)
# DIVS.W #-1,D1 after loading INT_MIN must set overflow without trapping
# and without writing an invalid quotient.
struct.pack_into(">9H",b,20*2048+268,0x223c,0x8000,0x0000,0x83fc,0xffff,0x23c1,0,0x184,0x60fe)
# Patch only the source operand of MOVE.W #imm,D4 after compilation.
struct.pack_into(">5H",b,20*2048+0x11c,0x383c,1,0x31c4,0x0188,0x60fe)
(root/"audio.iso").write_bytes(b)
# Program two DSP steps via the SH-2. X=MIXS0, Y=COEF0, B=0.
# The second step writes the previous accumulator to EFREG0.
build("effects",[0xd10f,0xd210,0x2122,0xd310,0x1131,0xd410,0x1143,0xaffe,9],
      [0x25b00800,0x0000a800,0x00020000,0x10020000])
fx=bytearray((root/"effects.iso").read_bytes())
fx[off:off+len(entry)]=entry
fx[20*2048:21*2048]=b[20*2048:21*2048]
(root/"effects.iso").write_bytes(fx)
# Write a marker to an odd-byte internal backup RAM location.
build("backup",[0xd10f,0xe02a,0x2100,0xaffe,9],[0x20180401])

# Materialize a complete work-RAM routine; its first word pair never occurs
# in the source. Six return sites distinguish a code page from a short patch.
build("loader", [
 0xd10f,0x6313,0xd20f,0xd410,0x324c,0x2322,0x7304,
 0xd20f,0x2322,0xe20b,*([0x7302,0x7302,0x2321]*6),
 0x412b,9
],[0x06010000,0xe0290009,0x10000,0xaffe0009])
# Explicit SH-2 upload of a small independent SCU program. Read 37 from
# bank 0, add 5, write bank 1, DMA it to work RAM and request an interrupt.
def dsp(name,program):
 words=[0xd10f,0xd210,0x2122,0x6213,0x7204]
 values=[0x25fe0080,0x8000]
 for op in program+[0x18000]:
  assert len(words)+2<=30
  words += [0xd300+15+len(values)-len(words)//2,0x2232 if len(values)-2<len(program) else 0x2132]
  values.append(op)
 build(name,words+[0xaffe,9],values)
dsp("dsp",[
 0x80000025,0x1c00,0x00060000,0x94000005,0x10003109,0x1d00,
 0x9c000000 | (0x06009000>>2),0xc0009101,0xf8000000])
# The active slave installs SR, notifies the master and sleeps. The input
# capture IRQ (vector 0x64, relative to slave VBR) must be what wakes it.
b=make([
 0xd10f,0xd210,0x2122,  # slave PC
 0xd310,0xd410,0x2342,  # interrupt handler
 0xd510,0xe602,0x2560,  # SSHON
 0xd710,0xd810,0x6072,0x8801,0x8bfc,
 0x2882,0x6072,0x882a,0x8bfc,0xaffe,9
],[0x06000250,0x06004080,0x06000590,0x060040a0,0x2010001f,0x06004100,0x21000000])
struct.pack_into(">7H",b,19*2048+128,0xe000,0x400e,0xd102,0xe001,0x2102,0x001b,0x0009)
struct.pack_into(">I",b,19*2048+144,0x06004100)
struct.pack_into(">4H",b,19*2048+160,0xe02a,0x2102,0xaffe,9)
(root/"capture.iso").write_bytes(b)
build("event",[0xaffe,9],[])
# The same cache address must retain separate values across a slave start.
# The slave stores 5 and passes it via shared work RAM. Master adds its 37.
b=make([0xd10f,0xe225,0x2122,0xd30f,0xd40f,0x2342,0xd50f,0xe602,0x2560,
        0xd70f,0x6072,0x8805,0x8bfc,0x6212,0x302c,0xaffe,9],
       [0xc0000ffc,0x06000250,0x06004080,0x2010001f,0x06004100])
struct.pack_into(">8H2I",b,19*2048+128,0xd103,0xe205,0x2122,0x6012,0xd302,
                 0x2302,0xaffe,9,0xc0000ffc,0x06004100)
(root/"cache.iso").write_bytes(b)
# The master posts one sequence number at a time. The slave increments
# its own counter for each new number and acknowledges in a separate word.
# This runs across many scheduler boundaries, including the initial SSHON.
b=make([0xd10f,0xd210,0x2122,0xd310,0xe402,0x2340,0xd50f,0xd610,0xe700,
        0x6052,0x3070,0x8bfc,0x7701,0x1571,0x4610,0x8bf8,
        0x6052,0x3070,0x8bfc,0xaffe,9],
       [0x06000250,0x06004080,0x2010001f,0x06004100,8192])
struct.pack_into(">9H",b,19*2048+128,0xd504,0xe700,0x5051,0x3070,0x89fc,
                 0x7701,0x2572,0xaff9,9)
struct.pack_into(">I",b,19*2048+148,0x06004100)
(root/"handoff.iso").write_bytes(b)
# Read two TOC words through the fixed CD port. Copy them to work RAM
# (DMA2), read them back and split them across the B bus (DMA1).
dsp("dspio",[
 0x98000000 | (0x05818000>>2),0xc0000002,0x1c00,
 0x9c000000 | (0x06009000>>2),0xc0011002,
 0x98000000 | (0x06009000>>2),0xc0010102,0x1d00,
 0x9c000000 | (0x05e00200>>2),0xc0009102,0xf8000000])

# Read the cartridge ID and write it to internal RAM. Then round-trip a
# marker through either the odd backup bus lane or expansion memory.
build("cartridge",[
 0xd10f,0xd210,0xd310,0xd411,0x6010,0x2200,
 0xe02a,0x2300,0x6030,0x7202,0x2200,
 0xe04b,0x2400,0x6040,0x7202,0x2200,0xaffe,9
],[0x24ffffff,0x20180401,0x24001001,0x22400001])
