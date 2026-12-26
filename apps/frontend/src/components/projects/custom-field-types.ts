import type { Component } from 'vue';
import {
  PhCalendarBlank,
  PhCheckSquare,
  PhHash,
  PhLink,
  PhList,
  PhTextAa,
} from '@phosphor-icons/vue';
import type { components } from '@/generated/api';

export type CustomFieldType = components['schemas']['CustomFieldType'];

export type CustomFieldSelectOption = { label: string; value: string };

type FieldTypeMeta = { label: string; icon: Component };

/**
 * 型ごとのメタ（デザインのアイコン対応: text-aa / hash / list / calendar-blank / link / check-square）。
 * `satisfies Record<CustomFieldType, …>` により、OpenAPI の CustomFieldType に
 * enum が増減すると型エラーになる（キーの過不足をコンパイル時に検出）。
 */
const CUSTOM_FIELD_TYPE_META = {
  text: { label: 'テキスト', icon: PhTextAa },
  number: { label: '数値', icon: PhHash },
  select: { label: '選択', icon: PhList },
  date: { label: '日付', icon: PhCalendarBlank },
  url: { label: 'URL', icon: PhLink },
  checkbox: { label: 'チェックボックス', icon: PhCheckSquare },
} satisfies Record<CustomFieldType, FieldTypeMeta>;

export const CUSTOM_FIELD_TYPES: { value: CustomFieldType; label: string; icon: Component }[] = (
  Object.keys(CUSTOM_FIELD_TYPE_META) as CustomFieldType[]
).map((value) => ({ value, ...CUSTOM_FIELD_TYPE_META[value] }));

export function customFieldTypeMeta(fieldType: CustomFieldType): FieldTypeMeta {
  return CUSTOM_FIELD_TYPE_META[fieldType];
}

/**
 * 「1行に1つ」形式の入力を select 型の options（label/value ペア）へ変換する（作成用）。
 * backend は空配列・空文字・重複 value を拒否するため、ここで空行除去と重複排除を行う。
 */
export function parseSelectOptions(text: string): CustomFieldSelectOption[] {
  const seen = new Set<string>();
  const options: CustomFieldSelectOption[] = [];
  for (const line of text.split('\n')) {
    const value = line.trim();
    if (!value || seen.has(value)) continue;
    seen.add(value);
    options.push({ label: value, value });
  }
  return options;
}

/** 編集フォームの選択肢の 1 行。`value` が `null` の行は新しく足した選択肢 */
export type SelectOptionRow = { value: string | null; label: string };

/** backend の `OPTION_IN_USE_MESSAGE` と同じ文字列。名前の重複の 409 と見分けるのに使う */
export const OPTION_IN_USE_PREFIX = '使用中の選択肢は外せません';

/** backend のレスポンスは Option<Value> のため、壊れた要素は捨てる */
export function toSelectOptionRows(options: unknown): SelectOptionRow[] {
  if (!Array.isArray(options)) return [];
  return options.flatMap((option) => {
    const { label, value } = (option ?? {}) as { label?: unknown; value?: unknown };
    return typeof label === 'string' && typeof value === 'string' && label && value
      ? [{ value, label }]
      : [];
  });
}

/**
 * 編集フォームの行を options へ変換する。タスクは `value` を持つので、既存の行の `value` は変えない。
 * backend は空の label と重複 value を本文なしの 400 にするため、送る前にここで止める。
 * label は前後の空白を除く。ただし `originalRows` から変わっていない行は、空白も含めて元のまま残す。
 */
export function buildSelectOptions(
  rows: SelectOptionRow[],
  originalRows: SelectOptionRow[] = [],
): { options: CustomFieldSelectOption[] } | { error: string } {
  const originalLabels = new Map(originalRows.map((row) => [row.value, row.label]));
  const labelByValue = new Map<string, string>();
  for (const row of rows) {
    if (row.value === null) continue;
    const label = row.label.trim();
    if (!label) return { error: '選択肢の表示名を入力してください' };
    labelByValue.set(row.value, label);
  }

  const options: CustomFieldSelectOption[] = [];
  for (const row of rows) {
    const label = row.label.trim();
    if (row.value !== null) {
      const untouched = originalLabels.get(row.value) === row.label;
      options.push({ label: untouched ? row.label : label, value: row.value });
      continue;
    }
    if (!label) continue;
    const conflict = labelByValue.get(label);
    if (conflict !== undefined) {
      return { error: `「${conflict}」と同じ値の選択肢がすでにあります` };
    }
    labelByValue.set(label, label);
    options.push({ label, value: label });
  }
  return options.length > 0 ? { options } : { error: '選択肢を1行に1つ以上入力してください' };
}

/** 行を 1 つ上か下へ動かした新しい配列を返す。動かせない端なら元の配列をそのまま返す */
export function moveSelectOptionRow<T extends SelectOptionRow>(
  rows: T[],
  index: number,
  delta: -1 | 1,
): T[] {
  const target = index + delta;
  if (target < 0 || target >= rows.length) return rows;
  const next = [...rows];
  next.splice(target, 0, ...next.splice(index, 1));
  return next;
}
