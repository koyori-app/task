import { describe, it, expect } from 'vitest';
import {
  buildSelectOptions,
  CUSTOM_FIELD_TYPES,
  customFieldTypeMeta,
  moveSelectOptionRow,
  parseSelectOptions,
  toSelectOptionRows,
} from '../custom-field-types';

describe('CUSTOM_FIELD_TYPES', () => {
  // enum との過不足は custom-field-types.ts の `satisfies Record<CustomFieldType, …>` が
  // コンパイル時に保証する（値追加/削除で型エラー）。ここでは各型がラベルとアイコンを
  // 持つことだけを実行時に確認する。
  it('全メンバーが meta（ラベル・アイコン）を持つ', () => {
    for (const type of CUSTOM_FIELD_TYPES) {
      expect(type.label.length).toBeGreaterThan(0);
      expect(type.icon).toBeTruthy();
    }
  });

  it('customFieldTypeMeta は型ごとの日本語ラベルを返す', () => {
    expect(customFieldTypeMeta('text').label).toBe('テキスト');
    expect(customFieldTypeMeta('select').label).toBe('選択');
    expect(customFieldTypeMeta('checkbox').label).toBe('チェックボックス');
  });
});

describe('parseSelectOptions', () => {
  it('1行1つの入力を label/value ペアへ変換する', () => {
    expect(parseSelectOptions('高\n中\n低')).toEqual([
      { label: '高', value: '高' },
      { label: '中', value: '中' },
      { label: '低', value: '低' },
    ]);
  });

  it('空行と前後の空白を除去する（backend は空文字・非トリム値を拒否する）', () => {
    expect(parseSelectOptions('  高  \n\n 低 \n')).toEqual([
      { label: '高', value: '高' },
      { label: '低', value: '低' },
    ]);
  });

  it('重複 value を排除する（backend は重複を拒否する）', () => {
    expect(parseSelectOptions('高\n高\n低')).toEqual([
      { label: '高', value: '高' },
      { label: '低', value: '低' },
    ]);
  });

  it('空文字・空白のみの入力は空配列を返す', () => {
    expect(parseSelectOptions('')).toEqual([]);
    expect(parseSelectOptions(' \n \n')).toEqual([]);
  });
});

describe('toSelectOptionRows', () => {
  it('options を順番どおりに行へ変換する', () => {
    expect(
      toSelectOptionRows([
        { label: '優先度：高', value: 'high' },
        { label: '低め', value: 'low' },
      ]),
    ).toEqual([
      { value: 'high', label: '優先度：高' },
      { value: 'low', label: '低め' },
    ]);
  });

  it('配列でない値と壊れた要素を捨てる', () => {
    expect(toSelectOptionRows(null)).toEqual([]);
    expect(toSelectOptionRows('高')).toEqual([]);
    expect(
      toSelectOptionRows([
        null,
        42,
        { label: '高' },
        { value: '中' },
        { label: '低', value: '低' },
      ]),
    ).toEqual([{ value: '低', label: '低' }]);
  });
});

describe('buildSelectOptions', () => {
  it('既存の行は表示名を変えても value を保つ', () => {
    expect(buildSelectOptions([{ value: 'high', label: ' 最優先 ' }])).toEqual({
      options: [{ label: '最優先', value: 'high' }],
    });
  });

  it('変わっていない既存の行は、表示名の前後の空白も元のまま残す', () => {
    const original = [
      { value: 'm', label: ' M ' },
      { value: 'l', label: ' L ' },
    ];
    expect(buildSelectOptions([{ value: 'l', label: 'L' }, original[0]], original)).toEqual({
      options: [
        { label: 'L', value: 'l' },
        { label: ' M ', value: 'm' },
      ],
    });
  });

  it('新しい行は value = label になり、空の新しい行は捨てる', () => {
    expect(
      buildSelectOptions([
        { value: 'high', label: '高' },
        { value: null, label: '  ' },
        { value: null, label: ' 中 ' },
      ]),
    ).toEqual({
      options: [
        { label: '高', value: 'high' },
        { label: '中', value: '中' },
      ],
    });
  });

  it('既存の行の空の表示名はエラーになる', () => {
    expect(buildSelectOptions([{ value: 'high', label: ' ' }])).toEqual({
      error: '選択肢の表示名を入力してください',
    });
  });

  it('選択肢が 0 件ならエラーになる', () => {
    const error = '選択肢を1行に1つ以上入力してください';
    expect(buildSelectOptions([])).toEqual({ error });
    expect(buildSelectOptions([{ value: null, label: '' }])).toEqual({ error });
  });

  it('新しい行が既存の行の value と重なれば、相手の表示名をエラーに入れる（並び順によらない）', () => {
    const existing = { value: 'high', label: '優先度：高' };
    const added = { value: null, label: 'high' };
    const error = '「優先度：高」と同じ値の選択肢がすでにあります';
    expect(buildSelectOptions([existing, added])).toEqual({ error });
    expect(buildSelectOptions([added, existing])).toEqual({ error });
  });

  it('新しい行どうしの重複はエラーになる', () => {
    expect(
      buildSelectOptions([
        { value: null, label: '中' },
        { value: null, label: '中 ' },
      ]),
    ).toEqual({ error: '「中」と同じ値の選択肢がすでにあります' });
  });

  it('表示名が同じでも value が違えば通る', () => {
    expect(
      buildSelectOptions([
        { value: 'high', label: '高' },
        { value: null, label: '高' },
      ]),
    ).toEqual({
      options: [
        { label: '高', value: 'high' },
        { label: '高', value: '高' },
      ],
    });
  });
});

describe('moveSelectOptionRow', () => {
  const rows = [
    { value: 'a', label: 'A' },
    { value: 'b', label: 'B' },
    { value: null, label: 'C' },
  ];

  it('行を 1 つ上・下へ動かし、元の配列は変えない', () => {
    expect(moveSelectOptionRow(rows, 1, -1)).toEqual([rows[1], rows[0], rows[2]]);
    expect(moveSelectOptionRow(rows, 1, 1)).toEqual([rows[0], rows[2], rows[1]]);
    expect(rows.map((row) => row.label)).toEqual(['A', 'B', 'C']);
  });

  it('先頭を上へ・末尾を下へは元の配列のまま', () => {
    expect(moveSelectOptionRow(rows, 0, -1)).toBe(rows);
    expect(moveSelectOptionRow(rows, 2, 1)).toBe(rows);
  });
});
