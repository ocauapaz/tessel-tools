// Self-contained baseline JPEG encoder (RGBA -> JFIF), no external deps —
// matching the hand-rolled PNG encoder in png-encoder.ts. Ported from the
// widely-used public implementation originally by Andreas Ritter
// (www.bytestrom.eu, 2009), as used in jpeg-js. Alpha is composited over
// black (screenshots are opaque, so this is a no-op in practice).
//
// Why JPEG: capture_screenshot returns the image inline as a tool result, and
// MCP clients cap result size (~1MB for Claude). A full-resolution play-mode
// PNG of a busy 3D scene blows past that; JPEG at quality ~80 is roughly a
// third the size and stays well under the cap.

/* eslint-disable */
const ZIGZAG = [
  0, 1, 5, 6, 14, 15, 27, 28,
  2, 4, 7, 13, 16, 26, 29, 42,
  3, 8, 12, 17, 25, 30, 41, 43,
  9, 11, 18, 24, 31, 40, 44, 53,
  10, 19, 23, 32, 39, 45, 52, 54,
  20, 22, 33, 38, 46, 51, 55, 60,
  21, 34, 37, 47, 50, 56, 59, 61,
  35, 36, 48, 49, 57, 58, 62, 63,
];

const STD_DC_LUMINANCE_NRCODES = [0, 0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0];
const STD_DC_LUMINANCE_VALUES = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const STD_AC_LUMINANCE_NRCODES = [0, 0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d];
const STD_AC_LUMINANCE_VALUES = [
  0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07,
  0x22, 0x71, 0x14, 0x32, 0x81, 0x91, 0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0,
  0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x25, 0x26, 0x27, 0x28,
  0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49,
  0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69,
  0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89,
  0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7,
  0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5,
  0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2,
  0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
  0xf9, 0xfa,
];

const STD_DC_CHROMINANCE_NRCODES = [0, 0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0];
const STD_DC_CHROMINANCE_VALUES = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11];
const STD_AC_CHROMINANCE_NRCODES = [0, 0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77];
const STD_AC_CHROMINANCE_VALUES = [
  0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71,
  0x13, 0x22, 0x32, 0x81, 0x08, 0x14, 0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0,
  0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17, 0x18, 0x19, 0x1a, 0x26,
  0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48,
  0x49, 0x4a, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68,
  0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
  0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
  0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3,
  0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda,
  0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2, 0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8,
  0xf9, 0xfa,
];


/**
 * The tables every image shares, made once: the Huffman codes (a code and its
 * length, by symbol), the code and the category of each coefficient value, and
 * the RGB to YUV products. The encoder once made them again for every image,
 * as 65,535 objects; a screenshot is encoded on the bridge's one thread, where
 * every millisecond holds up the other calls.
 */
interface HuffmanTable {
  code: Int32Array;
  length: Uint8Array;
}

function huffmanTable(nrcodes: number[], values: number[]): HuffmanTable {
  const table: HuffmanTable = { code: new Int32Array(256), length: new Uint8Array(256) };
  let codevalue = 0;
  let pos = 0;
  for (let k = 1; k <= 16; k++) {
    for (let j = 1; j <= nrcodes[k]; j++) {
      table.code[values[pos]] = codevalue;
      table.length[values[pos]] = k;
      pos++;
      codevalue++;
    }
    codevalue *= 2;
  }
  return table;
}

const YDC_HT = huffmanTable(STD_DC_LUMINANCE_NRCODES, STD_DC_LUMINANCE_VALUES);
const UVDC_HT = huffmanTable(STD_DC_CHROMINANCE_NRCODES, STD_DC_CHROMINANCE_VALUES);
const YAC_HT = huffmanTable(STD_AC_LUMINANCE_NRCODES, STD_AC_LUMINANCE_VALUES);
const UVAC_HT = huffmanTable(STD_AC_CHROMINANCE_NRCODES, STD_AC_CHROMINANCE_VALUES);

/** The bits of a coefficient value `v`, at `32767 + v`: its category (how many bits) and the bits themselves. */
const CATEGORY = new Uint8Array(65535);
const VALUE_BITS = new Int32Array(65535);
{
  let nrlower = 1;
  let nrupper = 2;
  for (let cat = 1; cat <= 15; cat++) {
    for (let nr = nrlower; nr < nrupper; nr++) {
      CATEGORY[32767 + nr] = cat;
      VALUE_BITS[32767 + nr] = nr;
    }
    for (let nrneg = -(nrupper - 1); nrneg <= -nrlower; nrneg++) {
      CATEGORY[32767 + nrneg] = cat;
      VALUE_BITS[32767 + nrneg] = nrupper - 1 + nrneg;
    }
    nrlower <<= 1;
    nrupper <<= 1;
  }
}

const RGB_YUV_TABLE = new Int32Array(2048);
for (let i = 0; i < 256; i++) {
  RGB_YUV_TABLE[i] = 19595 * i;
  RGB_YUV_TABLE[i + 256] = 38470 * i;
  RGB_YUV_TABLE[i + 512] = 7471 * i + 0x8000;
  RGB_YUV_TABLE[i + 768] = -11059 * i;
  RGB_YUV_TABLE[i + 1024] = -21709 * i;
  RGB_YUV_TABLE[i + 1280] = 32768 * i + 0x807fff;
  RGB_YUV_TABLE[i + 1536] = -27439 * i;
  RGB_YUV_TABLE[i + 1792] = -5329 * i;
}

interface QuantTables {
  YTable: Int32Array;
  UVTable: Int32Array;
  fdtbl_Y: Float32Array;
  fdtbl_UV: Float32Array;
}

const YQT = [
  16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69,
  56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22, 37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81,
  104, 113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];
const UVQT = [
  17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99,
  99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
  99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];
const AASF = [1.0, 1.387039845, 1.306562965, 1.175875602, 1.0, 0.785694958, 0.5411961, 0.275899379];

/** The quantization tables of a quality, kept: a run takes its screenshots at one quality. */
const quantTables = new Map<number, QuantTables>();

function quantTablesFor(quality: number): QuantTables {
  let q = quality;
  if (q <= 0) q = 1;
  if (q > 100) q = 100;
  const sf = q < 50 ? Math.floor(5000 / q) : Math.floor(200 - q * 2);
  const kept = quantTables.get(sf);
  if (kept !== undefined) return kept;
  const tables: QuantTables = { YTable: new Int32Array(64), UVTable: new Int32Array(64), fdtbl_Y: new Float32Array(64), fdtbl_UV: new Float32Array(64) };
  for (let i = 0; i < 64; i++) {
    let t = Math.floor((YQT[i] * sf + 50) / 100);
    if (t < 1) t = 1;
    else if (t > 255) t = 255;
    tables.YTable[ZIGZAG[i]] = t;
    let u = Math.floor((UVQT[i] * sf + 50) / 100);
    if (u < 1) u = 1;
    else if (u > 255) u = 255;
    tables.UVTable[ZIGZAG[i]] = u;
  }
  let k = 0;
  for (let row = 0; row < 8; row++) {
    for (let col = 0; col < 8; col++) {
      tables.fdtbl_Y[k] = 1.0 / (tables.YTable[ZIGZAG[k]] * AASF[row] * AASF[col] * 8.0);
      tables.fdtbl_UV[k] = 1.0 / (tables.UVTable[ZIGZAG[k]] * AASF[row] * AASF[col] * 8.0);
      k++;
    }
  }
  quantTables.set(sf, tables);
  return tables;
}

/** The most bytes one 8x8 block of three components can take: 192 coefficients of 27 bits, every byte stuffed. */
const MAX_MCU_BYTES = 2048;

class JpegEncoder {
  private readonly tables: QuantTables;
  private readonly quantized = new Int32Array(64);
  private readonly DU = new Int32Array(64);

  /** The output, grown as it fills, and where the next byte goes. */
  private out: Buffer = Buffer.allocUnsafe(0);
  private pos = 0;
  /** Bits not yet a whole byte, the first of them highest, and how many. */
  private bits = 0;
  private bitCount = 0;

  constructor(quality: number) {
    this.tables = quantTablesFor(quality);
  }

  /** Room for `bytes` more. */
  private reserve(bytes: number): void {
    if (this.pos + bytes <= this.out.length) return;
    const grown = Buffer.allocUnsafe(Math.max(this.out.length * 2, this.pos + bytes));
    this.out.copy(grown, 0, 0, this.pos);
    this.out = grown;
  }

  /** `length` bits of `code`, the highest first. A byte of all ones is followed by a zero byte, as JPEG has it. */
  private writeBits(code: number, length: number): void {
    let bits = (this.bits << length) | code;
    let count = this.bitCount + length;
    const out = this.out;
    let pos = this.pos;
    while (count >= 8) {
      count -= 8;
      const byte = (bits >>> count) & 0xff;
      out[pos++] = byte;
      if (byte === 0xff) out[pos++] = 0;
    }
    this.pos = pos;
    this.bits = bits & ((1 << count) - 1);
    this.bitCount = count;
  }

  private writeByte(value: number): void {
    this.out[this.pos++] = value & 0xff;
  }

  private writeWord(value: number): void {
    this.out[this.pos++] = (value >> 8) & 0xff;
    this.out[this.pos++] = value & 0xff;
  }

  /** The block's DCT, each coefficient divided by its quantizer and rounded, into `quantized`. */
  private fDCTQuant(data: Float32Array, fdtbl: Float32Array): void {
    let d0, d1, d2, d3, d4, d5, d6, d7;
    let dataOff = 0;
    for (let i = 0; i < 8; ++i) {
      d0 = data[dataOff];
      d1 = data[dataOff + 1];
      d2 = data[dataOff + 2];
      d3 = data[dataOff + 3];
      d4 = data[dataOff + 4];
      d5 = data[dataOff + 5];
      d6 = data[dataOff + 6];
      d7 = data[dataOff + 7];

      const tmp0 = d0 + d7;
      const tmp7 = d0 - d7;
      const tmp1 = d1 + d6;
      const tmp6 = d1 - d6;
      const tmp2 = d2 + d5;
      const tmp5 = d2 - d5;
      const tmp3 = d3 + d4;
      const tmp4 = d3 - d4;

      let tmp10 = tmp0 + tmp3;
      const tmp13 = tmp0 - tmp3;
      let tmp11 = tmp1 + tmp2;
      let tmp12 = tmp1 - tmp2;

      data[dataOff] = tmp10 + tmp11;
      data[dataOff + 4] = tmp10 - tmp11;

      const z1 = (tmp12 + tmp13) * 0.707106781;
      data[dataOff + 2] = tmp13 + z1;
      data[dataOff + 6] = tmp13 - z1;

      tmp10 = tmp4 + tmp5;
      tmp11 = tmp5 + tmp6;
      tmp12 = tmp6 + tmp7;

      const z5 = (tmp10 - tmp12) * 0.382683433;
      const z2 = 0.5411961 * tmp10 + z5;
      const z4 = 1.306562965 * tmp12 + z5;
      const z3 = tmp11 * 0.707106781;

      const z11 = tmp7 + z3;
      const z13 = tmp7 - z3;

      data[dataOff + 5] = z13 + z2;
      data[dataOff + 3] = z13 - z2;
      data[dataOff + 1] = z11 + z4;
      data[dataOff + 7] = z11 - z4;

      dataOff += 8;
    }

    dataOff = 0;
    for (let i = 0; i < 8; ++i) {
      d0 = data[dataOff];
      d1 = data[dataOff + 8];
      d2 = data[dataOff + 16];
      d3 = data[dataOff + 24];
      d4 = data[dataOff + 32];
      d5 = data[dataOff + 40];
      d6 = data[dataOff + 48];
      d7 = data[dataOff + 56];

      const tmp0p2 = d0 + d7;
      const tmp7p2 = d0 - d7;
      const tmp1p2 = d1 + d6;
      const tmp6p2 = d1 - d6;
      const tmp2p2 = d2 + d5;
      const tmp5p2 = d2 - d5;
      const tmp3p2 = d3 + d4;
      const tmp4p2 = d3 - d4;

      let tmp10p2 = tmp0p2 + tmp3p2;
      const tmp13p2 = tmp0p2 - tmp3p2;
      let tmp11p2 = tmp1p2 + tmp2p2;
      let tmp12p2 = tmp1p2 - tmp2p2;

      data[dataOff] = tmp10p2 + tmp11p2;
      data[dataOff + 32] = tmp10p2 - tmp11p2;

      const z1p2 = (tmp12p2 + tmp13p2) * 0.707106781;
      data[dataOff + 16] = tmp13p2 + z1p2;
      data[dataOff + 48] = tmp13p2 - z1p2;

      tmp10p2 = tmp4p2 + tmp5p2;
      tmp11p2 = tmp5p2 + tmp6p2;
      tmp12p2 = tmp6p2 + tmp7p2;

      const z5p2 = (tmp10p2 - tmp12p2) * 0.382683433;
      const z2p2 = 0.5411961 * tmp10p2 + z5p2;
      const z4p2 = 1.306562965 * tmp12p2 + z5p2;
      const z3p2 = tmp11p2 * 0.707106781;

      const z11p2 = tmp7p2 + z3p2;
      const z13p2 = tmp7p2 - z3p2;

      data[dataOff + 40] = z13p2 + z2p2;
      data[dataOff + 24] = z13p2 - z2p2;
      data[dataOff + 8] = z11p2 + z4p2;
      data[dataOff + 56] = z11p2 - z4p2;

      dataOff++;
    }

    const quantized = this.quantized;
    for (let i = 0; i < 64; ++i) {
      const fDCTVal = data[i] * fdtbl[i];
      quantized[i] = fDCTVal > 0.0 ? (fDCTVal + 0.5) | 0 : (fDCTVal - 0.5) | 0;
    }
  }

  private processDU(CDU: Float32Array, fdtbl: Float32Array, DC: number, HTDC: HuffmanTable, HTAC: HuffmanTable): number {
    const DU = this.DU;
    const quantized = this.quantized;
    this.fDCTQuant(CDU, fdtbl);
    for (let j = 0; j < 64; ++j) DU[ZIGZAG[j]] = quantized[j];
    const Diff = DU[0] - DC;
    DC = DU[0];
    if (Diff === 0) {
      this.writeBits(HTDC.code[0], HTDC.length[0]);
    } else {
      const pos = 32767 + Diff;
      const category = CATEGORY[pos];
      this.writeBits(HTDC.code[category], HTDC.length[category]);
      this.writeBits(VALUE_BITS[pos], category);
    }
    let end0pos = 63;
    for (; end0pos > 0 && DU[end0pos] === 0; end0pos--) {}
    if (end0pos === 0) {
      this.writeBits(HTAC.code[0x00], HTAC.length[0x00]);
      return DC;
    }
    let i = 1;
    while (i <= end0pos) {
      const startpos = i;
      for (; DU[i] === 0 && i <= end0pos; ++i) {}
      let nrzeroes = i - startpos;
      if (nrzeroes >= 16) {
        const lng = nrzeroes >> 4;
        for (let nrmarker = 1; nrmarker <= lng; ++nrmarker) this.writeBits(HTAC.code[0xf0], HTAC.length[0xf0]);
        nrzeroes = nrzeroes & 0xf;
      }
      const pos = 32767 + DU[i];
      const category = CATEGORY[pos];
      const symbol = (nrzeroes << 4) + category;
      this.writeBits(HTAC.code[symbol], HTAC.length[symbol]);
      this.writeBits(VALUE_BITS[pos], category);
      i++;
    }
    if (end0pos !== 63) this.writeBits(HTAC.code[0x00], HTAC.length[0x00]);
    return DC;
  }

  encode(rgba: Buffer, width: number, height: number): Buffer {
    const { YTable, UVTable, fdtbl_Y, fdtbl_UV } = this.tables;
    // A quarter of the pixels' bytes holds most frames; `reserve` grows it for the rest.
    this.out = Buffer.allocUnsafe(1024 + MAX_MCU_BYTES + Math.ceil((width * height) / 2));
    this.pos = 0;
    this.bits = 0;
    this.bitCount = 0;

    // Headers
    this.writeWord(0xffd8); // SOI
    // APP0/JFIF
    this.writeWord(0xffe0);
    this.writeWord(16);
    this.writeByte(0x4a);
    this.writeByte(0x46);
    this.writeByte(0x49);
    this.writeByte(0x46);
    this.writeByte(0);
    this.writeByte(1);
    this.writeByte(1);
    this.writeByte(0);
    this.writeWord(1);
    this.writeWord(1);
    this.writeByte(0);
    this.writeByte(0);
    // DQT
    this.writeWord(0xffdb);
    this.writeWord(132);
    this.writeByte(0);
    for (let i = 0; i < 64; i++) this.writeByte(YTable[i]);
    this.writeByte(1);
    for (let j = 0; j < 64; j++) this.writeByte(UVTable[j]);
    // SOF0
    this.writeWord(0xffc0);
    this.writeWord(17);
    this.writeByte(8);
    this.writeWord(height);
    this.writeWord(width);
    this.writeByte(3);
    this.writeByte(1);
    this.writeByte(0x11);
    this.writeByte(0);
    this.writeByte(2);
    this.writeByte(0x11);
    this.writeByte(1);
    this.writeByte(3);
    this.writeByte(0x11);
    this.writeByte(1);
    // DHT
    this.writeWord(0xffc4);
    this.writeWord(0x01a2);
    this.writeByte(0);
    for (let i = 0; i < 16; i++) this.writeByte(STD_DC_LUMINANCE_NRCODES[i + 1]);
    for (let i = 0; i <= 11; i++) this.writeByte(STD_DC_LUMINANCE_VALUES[i]);
    this.writeByte(0x10);
    for (let i = 0; i < 16; i++) this.writeByte(STD_AC_LUMINANCE_NRCODES[i + 1]);
    for (let i = 0; i <= 161; i++) this.writeByte(STD_AC_LUMINANCE_VALUES[i]);
    this.writeByte(1);
    for (let i = 0; i < 16; i++) this.writeByte(STD_DC_CHROMINANCE_NRCODES[i + 1]);
    for (let i = 0; i <= 11; i++) this.writeByte(STD_DC_CHROMINANCE_VALUES[i]);
    this.writeByte(0x11);
    for (let i = 0; i < 16; i++) this.writeByte(STD_AC_CHROMINANCE_NRCODES[i + 1]);
    for (let i = 0; i <= 161; i++) this.writeByte(STD_AC_CHROMINANCE_VALUES[i]);
    // SOS
    this.writeWord(0xffda);
    this.writeWord(12);
    this.writeByte(3);
    this.writeByte(1);
    this.writeByte(0);
    this.writeByte(2);
    this.writeByte(0x11);
    this.writeByte(3);
    this.writeByte(0x11);
    this.writeByte(0);
    this.writeByte(0x3f);
    this.writeByte(0);

    // Encode 8x8 macroblocks
    let DCY = 0;
    let DCU = 0;
    let DCV = 0;

    const YDU = new Float32Array(64);
    const UDU = new Float32Array(64);
    const VDU = new Float32Array(64);
    const quadWidth = width * 4;

    for (let y = 0; y < height; y += 8) {
      const insideRows = y + 8 <= height;
      for (let x = 0; x < width; x += 8) {
        const start = quadWidth * y + x * 4;
        if (insideRows && x + 8 <= width) {
          // The whole block is in the image: no edge to look for at each pixel.
          let pos = 0;
          for (let row = 0; row < 8; row++) {
            let p = start + row * quadWidth;
            for (let col = 0; col < 8; col++, pos++, p += 4) {
              const r = rgba[p];
              const g = rgba[p + 1];
              const b = rgba[p + 2];
              YDU[pos] = ((RGB_YUV_TABLE[r] + RGB_YUV_TABLE[g + 256] + RGB_YUV_TABLE[b + 512]) >> 16) - 128;
              UDU[pos] = ((RGB_YUV_TABLE[r + 768] + RGB_YUV_TABLE[g + 1024] + RGB_YUV_TABLE[b + 1280]) >> 16) - 128;
              VDU[pos] = ((RGB_YUV_TABLE[r + 1280] + RGB_YUV_TABLE[g + 1536] + RGB_YUV_TABLE[b + 1792]) >> 16) - 128;
            }
          }
        } else {
          for (let pos = 0; pos < 64; pos++) {
            const row = pos >> 3;
            const col = (pos & 7) * 4;
            let p = start + row * quadWidth + col;
            // Clamp to edges for non-multiple-of-8 dimensions.
            if (y + row >= height) p -= quadWidth * (y + row - height + 1);
            if (x + (col >> 2) >= width) p -= 4 * (x + (col >> 2) - width + 1);

            const r = rgba[p];
            const g = rgba[p + 1];
            const b = rgba[p + 2];

            YDU[pos] = ((RGB_YUV_TABLE[r] + RGB_YUV_TABLE[g + 256] + RGB_YUV_TABLE[b + 512]) >> 16) - 128;
            UDU[pos] = ((RGB_YUV_TABLE[r + 768] + RGB_YUV_TABLE[g + 1024] + RGB_YUV_TABLE[b + 1280]) >> 16) - 128;
            VDU[pos] = ((RGB_YUV_TABLE[r + 1280] + RGB_YUV_TABLE[g + 1536] + RGB_YUV_TABLE[b + 1792]) >> 16) - 128;
          }
        }

        this.reserve(MAX_MCU_BYTES);
        DCY = this.processDU(YDU, fdtbl_Y, DCY, YDC_HT, YAC_HT);
        DCU = this.processDU(UDU, fdtbl_UV, DCU, UVDC_HT, UVAC_HT);
        DCV = this.processDU(VDU, fdtbl_UV, DCV, UVDC_HT, UVAC_HT);
      }
    }

    // The last byte is filled with ones; with no bit waiting it is a whole byte of them, as this encoder always wrote.
    this.reserve(16);
    const fill = 8 - this.bitCount;
    this.writeBits((1 << fill) - 1, fill);
    this.writeWord(0xffd9); // EOI

    // A copy of its own size: the working buffer is larger than the image.
    return Buffer.from(this.out.subarray(0, this.pos));
  }
}

export function rgbaToJpeg(rgba: Buffer, width: number, height: number, quality = 80): Buffer {
  if (width <= 0 || height <= 0) throw new Error(`Invalid JPEG dimensions: ${width}x${height}`);
  const expected = width * height * 4;
  if (rgba.length < expected) throw new Error(`Buffer too small: got ${rgba.length}, need ${expected}`);
  const encoder = new JpegEncoder(quality);
  return encoder.encode(rgba, width, height);
}
