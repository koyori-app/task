import { afterEach, describe, expect, it, vi } from 'vitest';
import { mount, type VueWrapper } from '@vue/test-utils';
import { QueryClient, VueQueryPlugin } from '@tanstack/vue-query';

import TaskAttachments from '../TaskAttachments.vue';

/**
 * 実際のブラウザで、添付の PDF のプレビューを検める（`vp test --project pdf-browser --run`）。
 * 対象のブラウザは環境変数 PDF_PREVIEW_BROWSERS（コンマ区切り。既定は chromium）で選ぶ。
 *
 * 見るのは二つ。
 * - 本物の PDF が canvas に描かれる（ブラウザ組み込みの PDF の viewer に頼らぬ）
 * - PDF を名乗る別の種類のファイルが、文書として開かれず、script が走らぬ
 */

/** 「HELLO PDF」と一行だけ書いた最小の PDF を作る */
function buildPdf(): Uint8Array {
  const encoder = new TextEncoder();
  const stream = 'BT /F1 36 Tf 30 100 Td (HELLO PDF) Tj ET';
  const objects = [
    '<< /Type /Catalog /Pages 2 0 R >>',
    '<< /Type /Pages /Kids [3 0 R] /Count 1 >>',
    '<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>',
    `<< /Length ${stream.length} >>\nstream\n${stream}\nendstream`,
    '<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>',
  ];
  let body = '%PDF-1.4\n';
  const offsets: number[] = [];
  objects.forEach((object, index) => {
    offsets.push(body.length);
    body += `${index + 1} 0 obj\n${object}\nendobj\n`;
  });
  const xref = body.length;
  body += `xref\n0 ${objects.length + 1}\n0000000000 65535 f \n`;
  for (const offset of offsets) body += `${String(offset).padStart(10, '0')} 00000 n \n`;
  body += `trailer\n<< /Size ${objects.length + 1} /Root 1 0 R >>\nstartxref\n${xref}\n%%EOF\n`;
  return encoder.encode(body);
}

/** 先頭だけ %PDF- で、中身は script を持つ HTML */
const FAKE_PDF = new TextEncoder().encode(
  '%PDF-1.4\n<!doctype html><html><body><script>window.__pdfPreviewScriptRan = true;</script></body></html>\n',
);

let wrapper: VueWrapper | null = null;

afterEach(() => {
  wrapper?.unmount();
  wrapper = null;
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
  delete (window as unknown as Record<string, unknown>).__pdfPreviewScriptRan;
});

async function openPreview(content: Uint8Array) {
  vi.stubGlobal('fetch', async (request: Request | string) => {
    const url = typeof request === 'string' ? request : request.url;
    if (url.endsWith('/attachments')) {
      return Response.json({
        attachments: [
          {
            id: 'attachment-1',
            drive_file_id: 'file-1',
            name: 'spec.pdf',
            mime_type: 'application/pdf',
            size: content.byteLength,
            url: '/v1/drive/files/file-1/content',
            created_at: '2026-10-01T00:00:00Z',
          },
        ],
      });
    }
    return new Response(content as BodyInit);
  });
  wrapper = mount(TaskAttachments, {
    attachTo: document.body,
    props: { tenantId: 'tenant-1', projectId: 'project-1', taskId: 'TASK-1' },
    global: { plugins: [[VueQueryPlugin, { queryClient: new QueryClient() }]] },
  });
  const view = wrapper;
  // 一覧の取得は実ブラウザの時間で進むので、ボタンが出るまで待つ
  await vi.waitFor(
    () => expect(view.find('button[title="spec.pdf をプレビュー"]').exists()).toBe(true),
    { timeout: 10_000 },
  );
  await view.get('button[title="spec.pdf をプレビュー"]').trigger('click');
  return view;
}

/** canvas に、背景の白でない画素がどれだけあるか */
function inkPixels(canvas: HTMLCanvasElement): number {
  const context = canvas.getContext('2d');
  if (!context) return 0;
  const { data } = context.getImageData(0, 0, canvas.width, canvas.height);
  let ink = 0;
  for (let i = 0; i < data.length; i += 4) {
    if (data[i]! < 200 || data[i + 1]! < 200 || data[i + 2]! < 200) ink += 1;
  }
  return ink;
}

describe('添付の PDF のプレビュー（実ブラウザ）', () => {
  it('本物の PDF を canvas に描く', async () => {
    const view = await openPreview(buildPdf());
    await vi.waitFor(
      () => {
        expect(view.find('dialog canvas[data-pdf-page="1"]').exists()).toBe(true);
      },
      { timeout: 20_000 },
    );
    const canvas = view.get('dialog canvas[data-pdf-page="1"]').element as HTMLCanvasElement;
    // 描き終わるまで待つ（文字の画素が出る）
    await vi.waitFor(() => expect(inkPixels(canvas)).toBeGreaterThan(200), { timeout: 20_000 });
    expect(view.find('dialog [role="alert"]').exists()).toBe(false);
    expect(view.find('dialog iframe').exists()).toBe(false);
  });

  it('PDF を名乗る HTML は、文書として開かれず script も走らぬ', async () => {
    const createObjectURL = vi.spyOn(URL, 'createObjectURL');
    const view = await openPreview(FAKE_PDF);
    await vi.waitFor(() => expect(view.find('dialog [role="alert"]').exists()).toBe(true), {
      timeout: 20_000,
    });
    expect(view.get('dialog [role="alert"]').text()).toContain('PDF を表示できませんでした');
    expect(view.find('dialog canvas').exists()).toBe(false);
    for (const tag of ['iframe', 'object', 'embed', 'script']) {
      expect(view.find(`dialog ${tag}`).exists()).toBe(false);
    }
    expect(createObjectURL).not.toHaveBeenCalled();
    // 少し待っても走らぬ
    await new Promise((resolve) => setTimeout(resolve, 500));
    expect((window as unknown as Record<string, unknown>).__pdfPreviewScriptRan).toBeUndefined();
  });
});
