<script setup lang="ts">
import { computed } from 'vue';
import { PRIORITY_QUERY_LABELS, normalizeQueryValue as normalize } from '@/lib/task-query/suggest';
import { Dropdown, type DropdownItem, type DropdownSection } from '@koyori-app/ui-vue';
import {
  hasQualifierValue,
  qualifierValues,
  removeQualifierValue,
  setQualifierValues,
  toggleFlag,
  toggleSignedFlag,
} from '@/lib/task-query/edit';
import { tokenizeTaskQuery, type TaskQueryKey } from '@/lib/task-query/tokenize';
const props = defineProps<{
  modelValue: string;
  statuses: { id: string; name: string }[];
  labels: { id: string; name: string }[];
  members: { id: string; username: string }[];
  membersState?: { loading: boolean; error: boolean; onRetry: () => void };
}>();
const emit = defineEmits<{ 'update:modelValue': [value: string]; 'open:assignee': [] }>();
const keys = ['status', 'assignee', 'label', 'priority', 'due', 'is'] as const;
const names = {
  status: 'ステータス',
  assignee: '担当',
  label: 'ラベル',
  priority: '優先度',
  due: '期限',
  is: 'その他',
};
function selected(key: TaskQueryKey, value: string) {
  if (key === 'due' && value === '')
    return !tokenizeTaskQuery(props.modelValue).some(
      (t) => t.kind === 'qualifier' && t.key === 'due',
    );
  return tokenizeTaskQuery(props.modelValue).some(
    (t) =>
      t.kind === 'qualifier' &&
      t.key === key &&
      !t.negated &&
      t.values.some((v) => normalize(key, v) === normalize(key, value)),
  );
}
function relatedActive(key: (typeof keys)[number]) {
  return tokenizeTaskQuery(props.modelValue).some(
    (t) =>
      t.kind === 'qualifier' &&
      (t.key === key ||
        ((key === 'label' || key === 'assignee') &&
          t.key === 'no' &&
          t.values.some((v) => v.toLowerCase() === key)) ||
        (key === 'is' && ['author', 'in'].includes(t.key))),
  );
}
/** 「その他」のブロック関係の段。`-is:blocked` は「以外」を付けずに「着手できる」と読む */
const blockChoices = [
  { value: 'blocked', negated: true, label: '着手できる' },
  { value: 'blocked', negated: false, label: 'ブロック中' },
  { value: 'blocking', negated: false, label: '他を止めている' },
] as const;
/** 「その他」の作成のしかたの段。`-is:automated` は記録の無い既存のタスクも含めて「画面で作成・記録なし」と読む */
const originChoices = [
  { value: 'automated', negated: true, label: '画面で作成・記録なし' },
  { value: 'automated', negated: false, label: '自動で作成' },
] as const;
const otherChoices = [
  ['archived', 'アーカイブ済み'],
  ['subtask', 'サブタスクだけ'],
] as const;
function otherCaption() {
  const chosen = [
    ...[...blockChoices, ...originChoices]
      .filter((c) => hasQualifierValue(props.modelValue, 'is', c.value, c.negated))
      .map((c) => c.label),
    ...otherChoices.filter(([value]) => selected('is', value)).map(([, label]) => label),
    // 手入力の除外（`-is:archived` など）は「以外」を付ける
    // 既定の `-is:blocked` の後ろに足した項も数えるよう、除外の `is` 項をすべて見る
    ...tokenizeTaskQuery(props.modelValue)
      .flatMap((t) => (t.kind === 'qualifier' && t.key === 'is' && t.negated ? t.values : []))
      .filter((v) => !['blocked', 'automated'].includes(normalize('is', v)))
      .map(
        (v) =>
          `${[...otherChoices, ['blocking', '他を止めている'] as const].find(([value]) => value === normalize('is', v))?.[1] ?? v}以外`,
      ),
  ];
  if (!chosen.length) return names.is;
  return `${names.is}: ${chosen.length > 1 ? `${chosen.length} 件` : chosen[0]}`;
}
function caption(key: (typeof keys)[number]) {
  if (key === 'is') return otherCaption();
  if ((key === 'label' || key === 'assignee') && selected('no', key))
    return `${names[key]}: ${key === 'label' ? 'ラベルなし' : '担当者なし'}`;
  const positive = qualifierValues(props.modelValue, key);
  const excluded = qualifierValues(props.modelValue, key, true);
  const values = positive.length ? positive : excluded;
  return values.length
    ? `${names[key]}: ${values.length > 1 ? `${values.length} 件` : ((options(key) as DropdownItem[]).find((o) => normalize(key, JSON.parse(String(o.value))[1]) === normalize(key, values[0]!))?.label ?? values[0])}${!positive.length ? '以外' : ''}`
    : names[key];
}
function toggle(key: TaskQueryKey, value: string) {
  emit(
    'update:modelValue',
    selected(key, value)
      ? removeQualifierValue(props.modelValue, key, value)
      : setQualifierValues(props.modelValue, key, [
          ...qualifierValues(props.modelValue, key),
          value,
        ]),
  );
}
function options(key: (typeof keys)[number]): DropdownItem[] | DropdownSection[] {
  const choices =
    key === 'status'
      ? props.statuses.map((v) => [v.name, v.name])
      : key === 'label'
        ? props.labels.map((v) => [v.name, v.name])
        : key === 'assignee'
          ? [['@me', '自分'], ...props.members.map((v) => [v.username, v.username])]
          : key === 'priority'
            ? Object.entries(PRIORITY_QUERY_LABELS)
            : key === 'due'
              ? [
                  ['', '指定なし'],
                  ['overdue', '期限超過'],
                  ['<1d', '今日'],
                  ['<7d', '7 日以内'],
                  ['<30d', '30 日以内'],
                ]
              : otherChoices;
  const items: DropdownItem[] = choices.map(([value, label]) => ({
    value: JSON.stringify([key, value!]),
    label: label!,
    kind: key === 'due' ? 'radio' : 'checkbox',
    checked: selected(key, value!),
  }));
  if (key === 'label' || key === 'assignee')
    items.push({
      value: JSON.stringify(['no', key]),
      label: key === 'label' ? 'ラベルなし' : '担当者なし',
      kind: 'checkbox',
      checked: selected('no', key),
    });
  if (key === 'is')
    for (const [value, label] of [
      ['author:@me', '自分が作成'],
      ['in:title', 'タイトルだけを探す'],
      ['in:comment', 'コメントだけを探す'],
    ]) {
      const [k, v] = value!.split(':');
      items.push({
        value: JSON.stringify([k, v]),
        label: label!,
        kind: 'checkbox',
        checked: selected(k as TaskQueryKey, v!),
      });
    }
  if (key === 'is')
    return [
      {
        heading: 'ブロック関係',
        items: blockChoices.map((c) => ({
          value: JSON.stringify(['is', c.value, c.negated]),
          label: c.label,
          kind: 'checkbox',
          checked: hasQualifierValue(props.modelValue, 'is', c.value, c.negated),
        })),
      },
      {
        heading: '作成のしかた',
        items: originChoices.map((c) => ({
          value: JSON.stringify(['is', c.value, c.negated]),
          label: c.label,
          kind: 'checkbox',
          checked: hasQualifierValue(props.modelValue, 'is', c.value, c.negated),
        })),
      },
      { items },
    ];
  return items;
}
const menus = computed(() =>
  keys.map((key) => ({
    key,
    label: caption(key),
    items: options(key),
    active: relatedActive(key),
  })),
);
function select(_key: (typeof keys)[number], encoded: string) {
  const [key, value, negated] = JSON.parse(encoded) as [TaskQueryKey, string, boolean?];
  if (negated !== undefined)
    emit(
      'update:modelValue',
      toggleSignedFlag(
        props.modelValue,
        key,
        value,
        negated,
        !hasQualifierValue(props.modelValue, key, value, negated),
      ),
    );
  else if (key === 'due')
    emit('update:modelValue', setQualifierValues(props.modelValue, key, value ? [value] : []));
  else if (['no', 'is', 'author', 'in'].includes(key))
    emit('update:modelValue', toggleFlag(props.modelValue, key, value, !selected(key, value)));
  else toggle(key, value);
}
</script>
<template>
  <div class="flex flex-wrap items-center gap-2">
    <Dropdown
      v-for="menu in menus"
      :key="menu.key"
      variant="tertiary"
      top-layer
      :class="menu.active ? '[&>button]:[--button-background:var(--soft)]' : ''"
      :label="menu.label"
      :items="menu.items"
      :on-select="(value) => select(menu.key, value)"
      @click="menu.key === 'assignee' && emit('open:assignee')"
    /><span v-if="membersState?.loading" class="text-xs text-muted-foreground">担当者を取得中</span
    ><button
      v-if="membersState?.error"
      type="button"
      class="text-xs underline"
      @click="membersState.onRetry"
    >
      担当者を再取得
    </button>
  </div>
</template>
