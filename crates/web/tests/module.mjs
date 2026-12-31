// Runs an instrument's WebAssembly module and compares it with the same notes rendered natively.
//
//   node crates/web/tests/module.mjs MODULE.wasm NATIVE.wav KEY:START:VELOCITY,...
//
// The WAV is the native render of those notes at the same rate: 32-bit float, as render-NAME writes it.
import { readFileSync } from "node:fs";

const [, , wasmPath, wavPath, noteSpec] = process.argv;
const fail = (why) => { console.error("FAIL " + why); process.exit(1); };

const wav = readFileSync(wavPath);
let format, data;
for (let at = 12; at + 8 <= wav.length; ) {
  const id = wav.toString("latin1", at, at + 4), size = wav.readUInt32LE(at + 4), body = at + 8;
  if (id === "fmt ") format = { channels: wav.readUInt16LE(body + 2), rate: wav.readUInt32LE(body + 4), bits: wav.readUInt16LE(body + 14) };
  if (id === "data") data = { body, size };
  at = body + size + (size & 1);
}
if (format.bits !== 32 || format.channels !== 2) fail("the WAV is not 32-bit stereo");
const frames = data.size / 8;
const native = (frame, c) => wav.readFloatLE(data.body + (frame * 2 + c) * 4);

const module = new WebAssembly.Module(readFileSync(wasmPath));
const imports = WebAssembly.Module.imports(module);
if (imports.length) fail("the module imports " + JSON.stringify(imports));
const x = new WebAssembly.Instance(module).exports;

x.ruse_init(format.rate);
if (x.ruse_channels() !== 2) fail("the module runs " + x.ruse_channels() + " channels");
const length = x.ruse_describe();
const text = new TextDecoder().decode(new Uint8Array(x.memory.buffer, x.ruse_text(), length));
const described = JSON.parse(text);

const notes = noteSpec.split(",").map((n) => {
  const [key, start, velocity] = n.split(":").map(Number);
  return { key, frame: Math.round(start * format.rate), velocity };
});
const BLOCK = 128; // What an audio worklet asks for.
let peak = 0, worst = 0;
const bytes = x.memory.buffer.byteLength;
for (let at = 0; at < frames; at += BLOCK) {
  const n = Math.min(BLOCK, frames - at);
  for (const e of notes) if (e.frame >= at && e.frame < at + n) x.ruse_midi(0x90, e.key, e.velocity, e.frame - at);
  x.ruse_process(n);
  for (let c = 0; c < 2; c++) {
    const out = new Float32Array(x.memory.buffer, x.ruse_channel(c), n);
    for (let i = 0; i < n; i++) {
      peak = Math.max(peak, Math.abs(out[i]));
      worst = Math.max(worst, Math.abs(out[i] - native(at + i, c)));
      if (!Number.isFinite(out[i])) fail("sample " + (at + i) + " is not finite");
    }
  }
}
if (x.memory.buffer.byteLength !== bytes) fail("processing grew the memory");
if (peak < 0.01) fail("the module played nothing");
// The two builds take their sines and powers from different maths libraries.
if (worst > 1e-3) fail("the module and the native render differ by " + worst);
console.log(`PASS ${described.length ?? Object.keys(described).length} described, ${frames} frames, peak ${peak.toFixed(3)}, largest difference from native ${worst.toExponential(1)}`);
