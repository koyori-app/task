import { describe, expect, it } from 'vitest';

import ibisPackage from '@ibisjp/ibis-office/package.json';
import {
  OFFICE_VIEWER_VERSION,
  isOfficeFile,
  officeViewerOptions,
  officeViewerOrigin,
  officeViewerPageUrl,
} from '../office-viewer';

describe('office-viewer', () => {
  it('配る版は package の版と同じ', () => {
    expect(OFFICE_VIEWER_VERSION).toBe(ibisPackage.version);
  });

  it('docx・xlsx・pptx・csv・tsv だけを ibisOffice で開く', () => {
    const docx = 'application/vnd.openxmlformats-officedocument.wordprocessingml.document';
    expect(isOfficeFile({ name: '報告.docx', mime_type: docx })).toBe(true);
    expect(isOfficeFile({ name: 'a.XLSX', mime_type: 'application/octet-stream' })).toBe(true);
    expect(isOfficeFile({ name: 'a.pptx', mime_type: '' })).toBe(true);
    expect(isOfficeFile({ name: 'a.csv', mime_type: 'text/csv; charset=utf-8' })).toBe(true);
    expect(isOfficeFile({ name: 'a.tsv', mime_type: 'text/tab-separated-values' })).toBe(true);
    // PDF は pdf.js、txt と md は今の text のプレビュー
    expect(isOfficeFile({ name: 'a.pdf', mime_type: 'application/pdf' })).toBe(false);
    expect(isOfficeFile({ name: 'a.txt', mime_type: 'text/plain' })).toBe(false);
    expect(isOfficeFile({ name: 'a.md', mime_type: 'text/markdown' })).toBe(false);
    // 様子見の形式はまだ開かぬ
    expect(
      isOfficeFile({ name: 'a.odt', mime_type: 'application/vnd.oasis.opendocument.text' }),
    ).toBe(false);
  });

  it('拡張子と MIME が食い違う物は開かぬ', () => {
    expect(isOfficeFile({ name: 'a.docx', mime_type: 'text/html' })).toBe(false);
    expect(isOfficeFile({ name: 'a.csv', mime_type: 'application/pdf' })).toBe(false);
  });

  it('既定では頁の host の前に office-viewer. を付けた別の host から配る', () => {
    expect(officeViewerOrigin({ protocol: 'http:', host: 'localhost:5174' }, undefined)).toBe(
      'http://office-viewer.localhost:5174',
    );
    expect(
      officeViewerOrigin({ protocol: 'https:', host: 'task.example' }, 'https://viewer.example/'),
    ).toBe('https://viewer.example');
  });

  it('editor の頁は版ごとの dir にあり、message を返す先に task の origin を渡す', () => {
    const url = new URL(
      officeViewerPageUrl('https://office-viewer.task.example', 'https://task.example'),
    );
    expect(url.origin).toBe('https://office-viewer.task.example');
    expect(url.pathname).toBe(`/office-viewer/${OFFICE_VIEWER_VERSION}/index.html`);
    expect(url.searchParams.get('host')).toBe('1');
    expect(url.searchParams.get('origin')).toBe('https://task.example');
  });

  it('読むだけの形で開き、外へ取りに行く一覧を自前の物へ向ける', () => {
    const options = officeViewerOptions('https://office-viewer.task.example');
    expect(options.features).toMatchObject({
      localFiles: false,
      print: false,
      export: false,
      openLinks: false,
    });
    expect(options.ui).toMatchObject({ downloadButton: false, fontSetupPrompt: false });
    expect(options.resources.listUrl.startsWith('https://office-viewer.task.example/')).toBe(true);
    expect(options.resources.fontListUrl.startsWith('https://office-viewer.task.example/')).toBe(
      true,
    );
    expect(options.sourceUrl).toBe(
      `https://github.com/ibisjp/ibis-office/tree/v${OFFICE_VIEWER_VERSION}`,
    );
  });
});
