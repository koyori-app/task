/**
 * PDF の試験の試料。外の file は使わず、全部ここで組む（権利の問題が出ぬように）。
 * 字体も、画像の符号列も、手で組んだ物である。
 */

const encoder = new TextEncoder();

type PdfObject = { dict: string; stream?: Uint8Array };

/** 番号 1 の物を Catalog として、PDF 全体のバイト列を組む */
function buildPdf(objects: PdfObject[]): Uint8Array {
  const chunks: Uint8Array[] = [];
  let length = 0;
  const push = (part: Uint8Array | string) => {
    const bytes = typeof part === 'string' ? encoder.encode(part) : part;
    chunks.push(bytes);
    length += bytes.length;
  };
  push('%PDF-1.5\n');
  const offsets: number[] = [];
  objects.forEach((object, index) => {
    offsets.push(length);
    push(`${index + 1} 0 obj\n`);
    if (object.stream) {
      push(`<< ${object.dict} /Length ${object.stream.length} >>\nstream\n`);
      push(object.stream);
      push('\nendstream\nendobj\n');
    } else {
      push(`${object.dict}\nendobj\n`);
    }
  });
  const xref = length;
  push(`xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`);
  for (const offset of offsets) push(`${String(offset).padStart(10, '0')} 00000 n \n`);
  push(`trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`);
  const out = new Uint8Array(length);
  let at = 0;
  for (const chunk of chunks) {
    out.set(chunk, at);
    at += chunk.length;
  }
  return out;
}

const text = (value: string) => encoder.encode(value);

/** 「HELLO PDF」と一行だけ書いた最小の PDF（標準の字体） */
export function asciiPdf(): Uint8Array {
  return buildPdf([
    { dict: '<< /Type /Catalog /Pages 2 0 R >>' },
    { dict: '<< /Type /Pages /Kids [3 0 R] /Count 1 >>' },
    {
      dict: '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>',
    },
    { dict: '', stream: text('BT /F1 36 Tf 30 100 Td (HELLO PDF) Tj ET') },
    { dict: '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>' },
  ]);
}

/**
 * 頁の多い PDF（既定は 100 頁）。各頁に「PAGE <番号>」と大きく書く。A4 縦（595 × 842）。
 * 物の番号: 1 Catalog、2 Pages、3 Font、4 から頁と中身が二つずつ並ぶ
 */
export function manyPagesPdf(count = 100): Uint8Array {
  const objects: PdfObject[] = [
    { dict: '<< /Type /Catalog /Pages 2 0 R >>' },
    {
      dict: `<< /Type /Pages /Kids [${Array.from({ length: count }, (_, i) => `${4 + i * 2} 0 R`).join(' ')}] /Count ${count} >>`,
    },
    { dict: '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>' },
  ];
  for (let n = 1; n <= count; n += 1) {
    const page = 4 + (n - 1) * 2;
    objects.push({
      dict: `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents ${page + 1} 0 R /Resources << /Font << /F1 3 0 R >> >> >>`,
    });
    objects.push({ dict: '', stream: text(`BT /F1 72 Tf 60 700 Td (PAGE ${n}) Tj ET`) });
  }
  return buildPdf(objects);
}

/**
 * 3 頁のうち 2 頁目だけが描けない PDF。2 頁目の枠が、自分を子に持つ頁の木（Pages）を名乗る。
 * pdf.js は頁の数を 3 と読み、1 頁目と 3 頁目は描けるが、2 頁目の getPage は
 * 「Pages tree contains circular reference.」で断る（pdfjs-dist 6.5.438 で確かめた形）。
 */
export function brokenMiddlePagePdf(): Uint8Array {
  const pageDict = (contents: number) =>
    `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents ${contents} 0 R /Resources << /Font << /F1 3 0 R >> >> >>`;
  return buildPdf([
    { dict: '<< /Type /Catalog /Pages 2 0 R >>' },
    { dict: '<< /Type /Pages /Kids [4 0 R 6 0 R 7 0 R] /Count 3 >>' },
    { dict: '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>' },
    { dict: pageDict(5) },
    { dict: '', stream: text('BT /F1 36 Tf 30 100 Td (PAGE 1) Tj ET') },
    { dict: '<< /Type /Pages /Parent 2 0 R /Kids [6 0 R] /Count 1 >>' },
    { dict: pageDict(8) },
    { dict: '', stream: text('BT /F1 36 Tf 30 100 Td (PAGE 3) Tj ET') },
  ]);
}

/**
 * 横長（16:9、960 × 540）の頁を並べた PDF（既定は 30 頁）。各頁に「SLIDE <番号>」と書く。
 * スマホの縦の画面では、頁の背が低く、一つの画面に何頁も入る
 */
export function widePagesPdf(count = 30): Uint8Array {
  const objects: PdfObject[] = [
    { dict: '<< /Type /Catalog /Pages 2 0 R >>' },
    {
      dict: `<< /Type /Pages /Kids [${Array.from({ length: count }, (_, i) => `${4 + i * 2} 0 R`).join(' ')}] /Count ${count} >>`,
    },
    { dict: '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>' },
  ];
  for (let n = 1; n <= count; n += 1) {
    const page = 4 + (n - 1) * 2;
    objects.push({
      dict: `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 960 540] /Contents ${page + 1} 0 R /Resources << /Font << /F1 3 0 R >> >> >>`,
    });
    objects.push({ dict: '', stream: text(`BT /F1 96 Tf 60 220 Td (SLIDE ${n}) Tj ET`) });
  }
  return buildPdf(objects);
}

/**
 * 3 頁（A4 縦）のうち 1 頁目だけが描けない PDF。壊し方は brokenMiddlePagePdf と同じ
 * （1 頁目の枠が、自分を子に持つ頁の木を名乗る）。横に広く背の低い画面では、初めの範囲に 1 頁目しか入らぬ
 */
export function firstPageBrokenPdf(): Uint8Array {
  const pageDict = (contents: number) =>
    `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Contents ${contents} 0 R /Resources << /Font << /F1 3 0 R >> >> >>`;
  return buildPdf([
    { dict: '<< /Type /Catalog /Pages 2 0 R >>' },
    { dict: '<< /Type /Pages /Kids [4 0 R 5 0 R 7 0 R] /Count 3 >>' },
    { dict: '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>' },
    { dict: '<< /Type /Pages /Parent 2 0 R /Kids [4 0 R] /Count 1 >>' },
    { dict: pageDict(6) },
    { dict: '', stream: text('BT /F1 72 Tf 60 700 Td (PAGE 2) Tj ET') },
    { dict: pageDict(8) },
    { dict: '', stream: text('BT /F1 72 Tf 60 700 Td (PAGE 3) Tj ET') },
  ]);
}

/** 先頭だけ %PDF- で、中身は script を持つ HTML */
export function fakePdf(): Uint8Array {
  return text(
    '%PDF-1.4\n<!doctype html><html><body><script>window.__pdfPreviewScriptRan = true;</script></body></html>\n',
  );
}

type Point = [number, number];

/** TrueType の単純な字形（輪郭だけ。点は全部 on-curve） */
function glyph(contours: Point[][]): Uint8Array {
  const points = contours.flat();
  const xs = points.map((p) => p[0]);
  const ys = points.map((p) => p[1]);
  const size = 10 + contours.length * 2 + 2 + points.length + points.length * 4;
  const buffer = new ArrayBuffer(size);
  const view = new DataView(buffer);
  let at = 0;
  const i16 = (value: number) => {
    view.setInt16(at, value);
    at += 2;
  };
  const u16 = (value: number) => {
    view.setUint16(at, value);
    at += 2;
  };
  i16(contours.length);
  i16(Math.min(...xs));
  i16(Math.min(...ys));
  i16(Math.max(...xs));
  i16(Math.max(...ys));
  let end = -1;
  for (const contour of contours) {
    end += contour.length;
    u16(end);
  }
  u16(0); // 命令の長さ
  for (let i = 0; i < points.length; i += 1) view.setUint8(at++, 0x01);
  let previous = 0;
  for (const x of xs) {
    i16(x - previous);
    previous = x;
  }
  previous = 0;
  for (const y of ys) {
    i16(y - previous);
    previous = y;
  }
  return new Uint8Array(buffer, 0, at);
}

function checksum(bytes: Uint8Array): number {
  let sum = 0;
  for (let i = 0; i < bytes.length; i += 4) {
    const word =
      ((bytes[i] ?? 0) << 24) |
      ((bytes[i + 1] ?? 0) << 16) |
      ((bytes[i + 2] ?? 0) << 8) |
      (bytes[i + 3] ?? 0);
    sum = (sum + (word >>> 0)) >>> 0;
  }
  return sum;
}

function pad4(bytes: Uint8Array): Uint8Array {
  const padded = new Uint8Array(Math.ceil(bytes.length / 4) * 4);
  padded.set(bytes);
  return padded;
}

/** 字形 3 つ（四角・枠・十字）だけを持つ、手で組んだ TrueType の字体。字形の番号 1〜3 */
function buildFont(): Uint8Array {
  const glyphs = [
    new Uint8Array(0), // .notdef
    glyph([
      [
        [100, 0],
        [100, 700],
        [700, 700],
        [700, 0],
      ],
    ]),
    glyph([
      [
        [100, 0],
        [100, 700],
        [700, 700],
        [700, 0],
      ],
      [
        [200, 100],
        [600, 100],
        [600, 600],
        [200, 600],
      ],
    ]),
    glyph([
      [
        [300, 0],
        [300, 250],
        [100, 250],
        [100, 450],
        [300, 450],
        [300, 700],
        [500, 700],
        [500, 450],
        [700, 450],
        [700, 250],
        [500, 250],
        [500, 0],
      ],
    ]),
  ].map(pad4);
  const count = glyphs.length;

  const head = new DataView(new ArrayBuffer(54));
  head.setUint32(0, 0x00010000);
  head.setUint32(4, 0x00010000);
  head.setUint32(12, 0x5f0f3cf5);
  head.setUint16(16, 0x0003);
  head.setUint16(18, 1000);
  head.setInt16(36, 100);
  head.setInt16(38, 0);
  head.setInt16(40, 700);
  head.setInt16(42, 700);
  head.setUint16(46, 8);
  head.setInt16(48, 2);
  head.setInt16(50, 1); // loca は 32 bit

  const hhea = new DataView(new ArrayBuffer(36));
  hhea.setUint32(0, 0x00010000);
  hhea.setInt16(4, 880);
  hhea.setInt16(6, -120);
  hhea.setUint16(10, 1000);
  hhea.setInt16(12, 100);
  hhea.setInt16(14, 300);
  hhea.setInt16(16, 700);
  hhea.setInt16(18, 1);
  hhea.setUint16(34, count);

  const maxp = new DataView(new ArrayBuffer(32));
  maxp.setUint32(0, 0x00010000);
  maxp.setUint16(4, count);
  maxp.setUint16(6, 16);
  maxp.setUint16(8, 2);
  maxp.setUint16(14, 1);

  const hmtx = new DataView(new ArrayBuffer(count * 4));
  for (let i = 0; i < count; i += 1) {
    hmtx.setUint16(i * 4, 1000);
    hmtx.setInt16(i * 4 + 2, i === 0 ? 0 : 100);
  }

  const loca = new DataView(new ArrayBuffer((count + 1) * 4));
  let offset = 0;
  glyphs.forEach((g, i) => {
    loca.setUint32(i * 4, offset);
    offset += g.length;
  });
  loca.setUint32(count * 4, offset);
  const glyf = new Uint8Array(offset);
  offset = 0;
  for (const g of glyphs) {
    glyf.set(g, offset);
    offset += g.length;
  }

  const tables: [string, Uint8Array][] = [
    ['glyf', glyf],
    ['head', new Uint8Array(head.buffer)],
    ['hhea', new Uint8Array(hhea.buffer)],
    ['hmtx', new Uint8Array(hmtx.buffer)],
    ['loca', new Uint8Array(loca.buffer)],
    ['maxp', new Uint8Array(maxp.buffer)],
  ];
  const headerSize = 12 + tables.length * 16;
  const padded = tables.map(([, bytes]) => pad4(bytes));
  const total = headerSize + padded.reduce((sum, bytes) => sum + bytes.length, 0);
  const font = new Uint8Array(total);
  const view = new DataView(font.buffer);
  view.setUint32(0, 0x00010000);
  view.setUint16(4, tables.length);
  view.setUint16(6, 64);
  view.setUint16(8, 2);
  view.setUint16(10, 32);
  let at = headerSize;
  tables.forEach(([tag, bytes], i) => {
    const record = 12 + i * 16;
    for (let c = 0; c < 4; c += 1) font[record + c] = tag.charCodeAt(c);
    view.setUint32(record + 4, checksum(pad4(bytes)));
    view.setUint32(record + 8, at);
    view.setUint32(record + 12, bytes.length);
    font.set(padded[i] ?? new Uint8Array(0), at);
    at += (padded[i] ?? new Uint8Array(0)).length;
  });
  return font;
}

/**
 * 字体を埋め込んだ日本語の PDF。字体は手で組んだ 3 字形（四角・枠・十字）で、
 * 文字（日本語）は CID 経由でその字形を指す。システムの字体に頼らずに描ける。
 */
export function japaneseEmbeddedPdf(): Uint8Array {
  const font = buildFont();
  return buildPdf([
    { dict: '<< /Type /Catalog /Pages 2 0 R >>' },
    { dict: '<< /Type /Pages /Kids [3 0 R] /Count 1 >>' },
    {
      dict: '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>',
    },
    { dict: '', stream: text('BT /F1 60 Tf 30 90 Td <000100020003> Tj ET') },
    {
      dict: '<< /Type /Font /Subtype /Type0 /BaseFont /EmbeddedJa /Encoding /Identity-H /DescendantFonts [6 0 R] >>',
    },
    {
      dict: '<< /Type /Font /Subtype /CIDFontType2 /BaseFont /EmbeddedJa /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 7 0 R /CIDToGIDMap /Identity /DW 1000 >>',
    },
    {
      dict: '<< /Type /FontDescriptor /FontName /EmbeddedJa /Flags 4 /FontBBox [100 0 700 700] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 700 /StemV 80 /FontFile2 8 0 R >>',
    },
    { dict: `/Length1 ${font.length}`, stream: font },
  ]);
}

/**
 * 字体を埋め込まぬ日本語の PDF。文字は Shift_JIS の符号で、定義済みの CMap（90ms-RKSJ-H）に頼る。
 * 字形は、その環境の日本語の字体で描かれる。
 */
export function japaneseCMapPdf(): Uint8Array {
  return buildPdf([
    { dict: '<< /Type /Catalog /Pages 2 0 R >>' },
    { dict: '<< /Type /Pages /Kids [3 0 R] /Count 1 >>' },
    {
      dict: '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>',
    },
    { dict: '', stream: text('BT /F1 48 Tf 30 90 Td <93FA967B8CEA> Tj ET') },
    {
      dict: '<< /Type /Font /Subtype /Type0 /BaseFont /HeiseiMin-W3 /Encoding /90ms-RKSJ-H /DescendantFonts [6 0 R] >>',
    },
    {
      dict: '<< /Type /Font /Subtype /CIDFontType0 /BaseFont /HeiseiMin-W3 /CIDSystemInfo << /Registry (Adobe) /Ordering (Japan1) /Supplement 2 >> /FontDescriptor 7 0 R /DW 1000 >>',
    },
    {
      dict: '<< /Type /FontDescriptor /FontName /HeiseiMin-W3 /Flags 6 /FontBBox [-123 -257 1001 910] /ItalicAngle 0 /Ascent 723 /Descent -241 /CapHeight 709 /StemV 69 >>',
    },
  ]);
}

/**
 * JPEG2000（JPXDecode）の画像を含む PDF。画像は 64×64 の一色の灰色で、符号列を手で組んだ
 * （係数が全て 0 の一つの tile。復号すると、直流の持ち上げだけで一様な灰色になる）。
 * 復号に pdf.js の wasm が要る。
 */
export function jpxPdf(): Uint8Array {
  const codestream = new Uint8Array([
    0xff,
    0x4f, // SOC
    0xff,
    0x51,
    0x00,
    0x29,
    0x00,
    0x00, // SIZ
    0x00,
    0x00,
    0x00,
    0x40,
    0x00,
    0x00,
    0x00,
    0x40, // Xsiz Ysiz
    0x00,
    0x00,
    0x00,
    0x00,
    0x00,
    0x00,
    0x00,
    0x00, // XOsiz YOsiz
    0x00,
    0x00,
    0x00,
    0x40,
    0x00,
    0x00,
    0x00,
    0x40, // XTsiz YTsiz
    0x00,
    0x00,
    0x00,
    0x00,
    0x00,
    0x00,
    0x00,
    0x00, // XTOsiz YTOsiz
    0x00,
    0x01,
    0x07,
    0x01,
    0x01, // Csiz Ssiz XRsiz YRsiz
    0xff,
    0x52,
    0x00,
    0x0c,
    0x00,
    0x00,
    0x00,
    0x01,
    0x00, // COD
    0x00,
    0x04,
    0x04,
    0x00,
    0x01,
    0xff,
    0x5c,
    0x00,
    0x04,
    0x40,
    0x40, // QCD
    0xff,
    0x90,
    0x00,
    0x0a,
    0x00,
    0x00,
    0x00,
    0x00,
    0x00,
    0x00,
    0x00,
    0x01, // SOT
    0xff,
    0x93, // SOD
    0x00, // 空の packet
    0xff,
    0xd9, // EOC
  ]);
  return buildPdf([
    { dict: '<< /Type /Catalog /Pages 2 0 R >>' },
    { dict: '<< /Type /Pages /Kids [3 0 R] /Count 1 >>' },
    {
      dict: '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>',
    },
    { dict: '', stream: text('q 120 0 0 120 90 40 cm /Im1 Do Q') },
    {
      dict: '/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /JPXDecode',
      stream: codestream,
    },
  ]);
}

/** 頁ごとに寸法（横・縦の pt）を名指した PDF。各頁に PAGE n の字を置く */
function sizedPagesPdf(sizes: [number, number][]): Uint8Array {
  const objects: PdfObject[] = [
    { dict: '<< /Type /Catalog /Pages 2 0 R >>' },
    {
      dict: `<< /Type /Pages /Kids [${sizes.map((_, i) => `${4 + i * 2} 0 R`).join(' ')}] /Count ${sizes.length} >>`,
    },
    { dict: '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>' },
  ];
  sizes.forEach(([w, h], i) => {
    const page = 4 + i * 2;
    objects.push({
      dict: `<< /Type /Page /Parent 2 0 R /MediaBox [0 0 ${w} ${h}] /Contents ${page + 1} 0 R /Resources << /Font << /F1 3 0 R >> >> >>`,
    });
    objects.push({
      dict: '',
      stream: text(`BT /F1 48 Tf 40 ${Math.round(h / 2)} Td (PAGE ${i + 1}) Tj ET`),
    });
  });
  return buildPdf(objects);
}

/** 1 頁目が 16:9 の横長（960 × 540）で、後ろの 12 頁が A4 縦の PDF。画面に入る頁の数で画素の和が大きく変わる */
export function wideThenPortraitPdf(): Uint8Array {
  return sizedPagesPdf([
    [960, 540],
    ...Array.from({ length: 12 }, () => [595, 842] as [number, number]),
  ]);
}

/** 1 頁目が横 4 : 縦 1、2 頁目が横 1 : 縦 8 の PDF。2 頁目は一枚の canvas の上限に当たるほど縦に長い */
export function wideThenTallPdf(): Uint8Array {
  return sizedPagesPdf([
    [800, 200],
    [200, 1600],
  ]);
}
