// Per-channel time-domain checks only. Keep a bounded window in RAM;
// emit counts, positions and amplitudes, never samples or sample hashes.
export class Meter {
  constructor() {
    this.history = new Int32Array(1 << 18);
    this.table = new Int32Array(1 << 18).fill(-1);
    this.n = 0;
    this.zero = 0;
    this.longest = 0;
    this.clipped = 0;
    this.repeat = 0;
    this.lag = 0;
    this.best = 0;
    this.delay = 0;
    this.at = 0;
    this.first = -1;
    this.last = -1;
    this.peak = 0;
    this.energy = [0, 0];
    this.crossings = 0;
  }
  add(samples) {
    const a = this.history,
      mask = a.length - 1;
    for (let k = 0; k < samples.length; k += 2) {
      const n = this.n++,
        l = samples[k],
        r = samples[k + 1],
        v = (l & 65535) | (r << 16);
      this.energy[0] += l * l;
      this.energy[1] += r * r;
      if (((a[(n - 1) & mask] ^ v) & 32768) !== 0) this.crossings++;
      a[n & mask] = v;
      const amp = Math.max(Math.abs(l), Math.abs(r));
      this.peak = Math.max(amp, this.peak);
      if (amp >= 32767) this.clipped++;
      if (amp <= 8) {
        this.zero++;
      } else {
        if (this.first < 0) this.first = n;
        else this.longest = Math.max(this.longest, this.zero);
        this.last = n;
        this.zero = 0;
      }
      if (this.lag && v === a[(n - this.lag) & mask] && this.zero < 128) {
        if (++this.repeat > this.best) {
          this.at = n + 1 - this.repeat;
          this.best = this.repeat;
          this.delay = this.lag;
        }
        continue;
      }
      this.repeat = this.lag = 0;
      if (amp <= 64 || n < 16) continue;
      const h =
        (Math.imul(v, 0x9e3779b9) ^
          Math.imul(a[(n - 6) & mask], 0x85ebca77) ^
          a[(n - 15) & mask]) >>>
        14;
      const old = this.table[h];
      this.table[h] = n;
      if (old < 16 || n - old < 256 || n - old >= mask - 16) continue;
      let j = 0;
      while (j < 16 && a[(old - j) & mask] === a[(n - j) & mask]) j++;
      if (j === 16) {
        this.lag = n - old;
        this.repeat = 16;
      }
    }
  }
  report() {
    const sec = (n) => +(n / 44100).toFixed(4);
    return {
      samples: this.n,
      peak: this.peak,
      rms: this.energy.map((x) =>
        Math.round(Math.sqrt(x / Math.max(1, this.n))),
      ),
      clipped: this.clipped,
      zeroCrossingRate: +(this.crossings / Math.max(1, this.n)).toFixed(4),
      onset: this.first < 0 ? null : sec(this.first),
      end: this.last < 0 ? null : sec(this.last),
      quiet: sec(this.longest),
      repeat: sec(this.best),
      at: sec(this.at),
      period: sec(this.delay),
    };
  }
}
