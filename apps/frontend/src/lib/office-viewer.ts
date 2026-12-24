/**
 * Office の文書（docx・xlsx・pptx・csv・tsv）のプレビューに使う ibisOffice の置き場と設定。
 *
 * 添付のプレビューと、後で作るドライブの画面の両方がこの module を使う。
 * 部品（OfficePreview.vue）は bytes だけを受け取り、権限の判じは bytes を取る側が持つ。
 *
 * ibisOffice は task とは別の host（例: `office-viewer.<task の host>`）から配る。
 * 別の host なら task の cookie（Domain 無しの host-only）は送られず、iframe の中の script は
 * task の API にも DOM にも届かない。配りの header は server/office-viewer-headers.ts にある。
 */

/** ibisOffice の版。package.json（catalog）の版と同じでなければならない（試験で確かめる） */
export const OFFICE_VIEWER_VERSION = '0.8.13';

/** 配る道の頭。版ごとの dir の下に editor の file を置く */
export const OFFICE_VIEWER_PREFIX = '/office-viewer/';

/** 別の host の名の頭。`VITE_OFFICE_VIEWER_ORIGIN` が無い時、task の host の前に付けて作る */
export const OFFICE_VIEWER_HOST_PREFIX = 'office-viewer.';

/** 開いてから「描けた」が来るまでの上限。超えたら download へ逃がす */
export const OFFICE_VIEWER_TIMEOUT_MS = 30_000;

/** 初めに読み込む量の目安（wasm を圧縮した大きさ）。利用者に見せる */
export const OFFICE_VIEWER_DOWNLOAD_HINT = '約 30 MB';

/** 小さな画面の目安。これより狭い時は、button を押すまで読み込まない */
export const OFFICE_VIEWER_NARROW_QUERY = '(max-width: 640px)';

/**
 * ibisOffice で開く形式（拡張子）。ibisOffice が開ける物のうち、自作の試料で崩れずに開け、
 * 上流に重い既知の不具合が無いと判じた物だけを入れる。PDF は pdf.js の viewer、
 * txt と md は今の text のプレビューのまま。
 */
const OFFICE_EXTENSIONS = new Set(['docx', 'xlsx', 'pptx', 'csv', 'tsv']);

/** 拡張子と MIME の組み。MIME が無い・汎用（octet-stream）の時は拡張子だけで判じる */
const OFFICE_MIME_TYPES: Record<string, string[]> = {
  docx: ['application/vnd.openxmlformats-officedocument.wordprocessingml.document'],
  xlsx: ['application/vnd.openxmlformats-officedocument.spreadsheetml.sheet'],
  pptx: ['application/vnd.openxmlformats-officedocument.presentationml.presentation'],
  csv: ['text/csv', 'application/csv', 'text/plain'],
  tsv: ['text/tab-separated-values', 'text/plain'],
};

const GENERIC_MIME_TYPES = new Set(['', 'application/octet-stream', 'binary/octet-stream']);

export function fileExtension(name: string): string {
  const dot = name.lastIndexOf('.');
  return dot < 0 ? '' : name.slice(dot + 1).toLowerCase();
}

/**
 * ibisOffice で開く file か。拡張子が表にあり、MIME がその拡張子の物か汎用の物の時だけ true。
 * 拡張子と MIME が食い違う時（例: `.docx` を名乗る `text/html`）は開かない。
 */
export function isOfficeFile(file: { name: string; mime_type: string }): boolean {
  const ext = fileExtension(file.name);
  if (!OFFICE_EXTENSIONS.has(ext)) return false;
  const mime = file.mime_type.toLowerCase().split(';')[0]?.trim() ?? '';
  return GENERIC_MIME_TYPES.has(mime) || (OFFICE_MIME_TYPES[ext] ?? []).includes(mime);
}

/**
 * ibisOffice を配る origin。`VITE_OFFICE_VIEWER_ORIGIN` があればそれ、無ければ
 * 今の頁の host の前に `office-viewer.` を付けた物（開発の `localhost:5174` なら
 * `office-viewer.localhost:5174`）。
 */
export function officeViewerOrigin(
  pageLocation: Pick<Location, 'protocol' | 'host'> = window.location,
  configured: string | undefined = import.meta.env.VITE_OFFICE_VIEWER_ORIGIN,
): string {
  if (configured) return new URL(configured).origin;
  return `${pageLocation.protocol}//${OFFICE_VIEWER_HOST_PREFIX}${pageLocation.host}`;
}

/** iframe に入れる editor の頁の URL。`origin` は ibisOffice が message を返す先（task の頁の origin） */
export function officeViewerPageUrl(officeOrigin: string, hostOrigin: string): string {
  const url = new URL(`${OFFICE_VIEWER_PREFIX}${OFFICE_VIEWER_VERSION}/index.html`, officeOrigin);
  url.searchParams.set('host', '1');
  url.searchParams.set('origin', hostOrigin);
  return url.href;
}

/**
 * 読むだけで開く時の option（`attachIframe` の `options`）。
 * - 編集・保存・書き出し・印刷・手元の file・外への link を閉じる。
 * - 字体と効果音の一覧は自前の物を指し、外（GitHub）へ取りに行かせない。
 * - 「Help > source code」の行き先は upstream（改変せずに使う）。
 */
export function officeViewerOptions(officeOrigin: string) {
  const resources = `${officeOrigin}${OFFICE_VIEWER_PREFIX}resources/`;
  return {
    locale: 'ja' as const,
    ui: {
      closeButton: false,
      downloadButton: false,
      startWindow: false,
      fontSetupPrompt: false,
    },
    features: {
      localFiles: false,
      print: false,
      export: false,
      openLinks: false,
      fontDownload: true,
    },
    resources: {
      listUrl: `${resources}resource-list.txt`,
      fontListUrl: `${resources}font-list.txt`,
    },
    sourceUrl: `https://github.com/ibisjp/ibis-office/tree/v${OFFICE_VIEWER_VERSION}`,
  };
}
