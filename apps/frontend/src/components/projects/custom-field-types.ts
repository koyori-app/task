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
import { codePointLength } from '@/lib/code-points';

export type CustomFieldType = components['schemas']['CustomFieldType'];

export type CustomFieldSelectOption = { label: string; value: string };

// backend の SELECT_OPTIONS_MAX / SELECT_OPTION_TEXT_MAX（payload/src/custom_fields.rs）と同じ値
const SELECT_OPTIONS_MAX = 200;
const SELECT_OPTION_TEXT_MAX = 100;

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
 * 「1行に1つ」形式の入力を select 型の options（label/value ペア）へ変換する。
 * backend は空配列・空文字・重複 value を拒否するため、ここで空行除去と重複排除を行う。
 *
 * backend は label と value が異なる option を許可し、タスクの表示名には label を使う
 * （API 経由で作られたフィールドは label !== value になり得る）。この編集 UI は value のみを
 * 行として扱うため、`existing` に既存 options を渡すと value 一致で label を引き継ぎ、
 * 触っていない選択肢の表示名が value で上書きされるのを防ぐ。
 */
export function parseSelectOptions(text: string, existing?: unknown): CustomFieldSelectOption[] {
  const labelByValue = new Map<string, string>();
  if (Array.isArray(existing)) {
    for (const option of existing) {
      if (!option || typeof option !== 'object') continue;
      const { label, value } = option as { label?: unknown; value?: unknown };
      if (typeof label !== 'string' || typeof value !== 'string') continue;
      if (!label || !value) continue;
      labelByValue.set(value, label);
    }
  }

  const seen = new Set<string>();
  const options: CustomFieldSelectOption[] = [];
  for (const line of text.split('\n')) {
    const value = line.trim();
    if (!value || seen.has(value)) continue;
    seen.add(value);
    options.push({ label: labelByValue.get(value) ?? value, value });
  }
  return options;
}

/**
 * 送る前に分かる選択肢の誤り（空・件数・長さ）。無ければ null。
 * 文字数は backend と同じコードポイント単位で数える。
 */
export function selectOptionsError(options: CustomFieldSelectOption[]): string | null {
  if (options.length === 0) return '選択肢を1行に1つ以上入力してください';
  if (options.length > SELECT_OPTIONS_MAX) {
    return `選択肢は${SELECT_OPTIONS_MAX}件までです`;
  }
  for (const [index, { label, value }] of options.entries()) {
    if (codePointLength(value) > SELECT_OPTION_TEXT_MAX) {
      return `選択肢は1つ${SELECT_OPTION_TEXT_MAX}文字までです（空行と重複を除いて${index + 1}件目の「${Array.from(value).slice(0, SELECT_OPTION_TEXT_MAX).join('')}…」）`;
    }
    // 表示名だけが長い選択肢は、value を保ったまま表示名を縮めれば直る。外させるとタスクの値が切れる
    if (codePointLength(label) > SELECT_OPTION_TEXT_MAX) {
      return `選択肢「${value}」の表示名が${SELECT_OPTION_TEXT_MAX}文字を超えています。値はそのままで、表示名を${SELECT_OPTION_TEXT_MAX}文字以内に縮めてください`;
    }
  }
  return null;
}

/**
 * ProjectCustomFieldResponse.options（`{ label, value }[]` 相当の JSON）を
 * 編集フォームの「1行に1つ」テキストへ戻す（parseSelectOptions の逆）。
 * backend のレスポンスは Option<Value> のため防御的に扱う。
 */
export function serializeSelectOptions(options: unknown): string {
  if (!Array.isArray(options)) return '';
  return options
    .map((option) =>
      option && typeof option === 'object' && 'value' in option
        ? String((option as { value: unknown }).value)
        : '',
    )
    .filter((value) => value.length > 0)
    .join('\n');
}
