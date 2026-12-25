<script setup lang="ts">
import { LazyCreateTaskDialog as CreateTaskDialog } from '@/components/lazy-components';
import LoadErrorState from '@/components/LoadErrorState.vue';
import { History, ListPlus, Loader2 } from '@lucide/vue';
import { useQuery, useQueryClient } from '@tanstack/vue-query';
import { OpenApiVueQueryError } from '@koyori-app/openapi-vue-query';
import {
  computed,
  defineAsyncComponent,
  nextTick,
  onBeforeUnmount,
  onMounted,
  ref,
  shallowRef,
  useTemplateRef,
  watch,
} from 'vue';

import TaskRefHoverCard from '@/components/tasks/TaskRefHoverCard.vue';
import { AvatarGroup, Button } from '@koyori-app/ui-vue';
import { useDocumentCollab } from '@/composables/useDocumentCollab';
import { useKeyboardShortcuts } from '@/composables/useKeyboardShortcuts';
import { useProjectFileUpload } from '@/composables/useProjectFileUpload';
import { renderOnServer, TRANSIENT_FAILURE_RETRIES } from '@/composables/useRenderedDescription';
import type { components } from '@/generated/api';
import type { ProjectUuid, TenantUuid } from '@/lib/api-ids';
import {
  apiClient,
  DRIVE_FILE_PATH,
  DRIVE_FILES_PATH,
  driveFileContentQueryOptions,
  driveFileQueryOptions,
  driveFileRevisionQueryOptions,
  driveFileRevisionsQueryOptions,
  driveFileTasksQueryOptions,
  fetchClient,
  holdSessionRedirect,
  projectRootFoldersQueryOptions,
  useAssignableUsersQuery,
  useMeQuery,
} from '@/lib/api-vue-query';
import { SCHEMA_VERSION } from '@/lib/documents/editor/schema';
import { classifyLink } from '@/lib/external-link';
import { KFM_CONTENT_CLASS } from '@/lib/remark-gfm/content-class';
import {
  documentFileName,
  documentTitle,
  isDocumentFile,
  MAX_DOCUMENT_TITLE_LENGTH,
} from '@/lib/documents/name';
import { type OutlineItem, outlineFromElement } from '@/lib/documents/outline';
import { enqueueRename } from '@/lib/documents/renameQueue';
import { selectionTitle } from '@/lib/documents/selection';
import { decorateTaskRefs, EDITOR_TASK_REF_CLASS } from '@/lib/documents/task-ref-chip';
import { formatTaskDate, taskSeqKey } from '@/lib/task-display';
import { findMarkers, lookup, toPlainText } from '@/lib/comment-mention';
import { nameTableOf } from '@/lib/comment-mention-extensions';
import DocumentOutline from './DocumentOutline.vue';
// KFM のサイドカー CSS（タスク詳細の TaskDetailHub と同じ組）
import '@/lib/remark-gfm/style.css';
import '@/lib/remark-koyori-alerts/style.css';
import '@/lib/rehype-starry-night/style.css';
import '@/lib/rehype-kfm-code/style.css';
import '@/lib/remark-kfm-embed/style.css';
import '@/lib/remark-kfm-permalink/style.css';
import '@/lib/rehype-kfm-link-favicon/style.css';
import '@/lib/remark-kfm-mermaid/style.css';

// エディタ（Tiptap と yjs）と履歴は、書き込める人が開いたときだけ読む
const DocumentEditor = defineAsyncComponent(() => import('./DocumentEditor.vue'));
const DocumentHistory = defineAsyncComponent(() => import('./DocumentHistory.vue'));

type CreatedTask = components['schemas']['TaskDetailResponse'];
type FileRevision = components['schemas']['FileRevisionSummary'];
type EditorHandle = {
  getMarkdown: () => string;
  focus: () => void;
  selectionText: () => string;
  scrollTo: (pos: number) => void;
  setMarkdown: (markdown: string) => void;
};

const ATTACHMENTS_PATH =
  '/v1/tenants/{tenant_id}/projects/{project_id}/tasks/{id}/attachments' as const;
const STATUSES_PATH = '/v1/tenants/{tenant_id}/projects/{project_id}/statuses' as const;
const LEAVE_CONFIRM = '保存していない変更があります。破棄して移動しますか？';

const props = defineProps<{
  tenantId: TenantUuid;
  tenantSlug: string;
  projectId: ProjectUuid;
  projectKey: string;
  fileId: string;
  /** サーバ（+data.ts）が描画した本文 HTML と、その描画元。描画元が最新本文と一致するときだけ使う */
  initialHtml: string | null;
  initialSource: string | null;
}>();

const queryClient = useQueryClient();

function isNotFoundError(error: unknown) {
  return error instanceof OpenApiVueQueryError && error.response?.status === 404;
}

const rootQuery = useQuery(
  computed(() => projectRootFoldersQueryOptions(props.tenantId, props.projectId)),
);
const metaQuery = useQuery(
  computed(() => ({ ...driveFileQueryOptions(props.tenantId, props.fileId), retry: false })),
);
const contentQuery = useQuery(
  computed(() => ({ ...driveFileContentQueryOptions(props.fileId), retry: false })),
);
const tasksQuery = useQuery(
  computed(() => driveFileTasksQueryOptions(props.tenantId, props.fileId)),
);
const meQuery = useMeQuery();

const meta = computed(() => metaQuery.data.value ?? null);
const content = computed(() => contentQuery.data.value?.body ?? null);
const title = computed(() => (meta.value ? documentTitle(meta.value.name) : ''));
const linkedTasks = computed(() => tasksQuery.data.value?.tasks ?? []);

const isLoading = computed(
  () => rootQuery.isPending.value || metaQuery.isPending.value || contentQuery.isPending.value,
);
// 404 だけを「見つかりません」にし、5xx・通信断は失敗（再試行つき）として分ける
const isMetaNotFound = computed(() => isNotFoundError(metaQuery.error.value));
// どれも編集中に取り直す（セッション切れの間は 401 になる）。その失敗では、手元の値を残して編集中の画面を替えない
const isError = computed(
  () =>
    rootQuery.isLoadingError.value ||
    metaQuery.isLoadingError.value ||
    isMetaNotFound.value ||
    contentQuery.isLoadingError.value,
);
function retryFailed() {
  if (rootQuery.isError.value) void rootQuery.refetch();
  if (metaQuery.isError.value) void metaQuery.refetch();
  if (contentQuery.isError.value) void contentQuery.refetch();
}
const rootId = computed(() => rootQuery.data.value?.[0]?.id ?? null);
// プロジェクトのドキュメント置き場の直下に無いファイルと、.md 以外のファイルはこの画面では扱わない
// （URL には任意のファイル ID を入れられる。一覧も同じ isDocumentFile で絞る）。置き場が無い
// プロジェクトでは何も扱わない（folder_id が null の Drive 直下のファイルと取り違えない）
const isNotFound = computed(
  () =>
    !!meta.value &&
    // 取り直しに失敗しても、手元の一覧で判定を続ける
    rootQuery.data.value !== undefined &&
    (!rootId.value || meta.value.folder_id !== rootId.value || !isDocumentFile(meta.value)),
);

/** 画面（本文・関連タスク）が出ているか。テンプレートの分岐と T のショートカットで共有する */
const isReady = computed(
  () => !isLoading.value && !isError.value && !isNotFound.value && !!meta.value,
);

const metaKey = computed(() => driveFileQueryOptions(props.tenantId, props.fileId).queryKey);
const tasksKey = computed(() => driveFileTasksQueryOptions(props.tenantId, props.fileId).queryKey);

// ---- 共同編集 ----
// 本文に貼り付けたファイルはプロジェクトの Drive へ上げ、本文に入れる
const uploadFile = useProjectFileUpload(
  () => props.tenantId,
  () => props.projectId,
);
const bodyUploading = ref(false);

/** flush が本文を書いた。本文のキャッシュを置き換え、メタデータ・関連タスク・版を取り直す */
function onFlushed(markdown: string | null) {
  void queryClient.invalidateQueries({ queryKey: metaKey.value });
  const { queryKey } = driveFileContentQueryOptions(props.fileId);
  if (markdown === null || !showEditor.value) {
    // エディタが出ている間は古い印だけ付ける。今取りに行くと、失敗したときに編集中の画面がエラーの
    // 表示に替わる。閲覧に替わった後なら、替わるときに始めた取得が flush の前の本文を返し得るので取り直す
    void queryClient.invalidateQueries({
      queryKey,
      refetchType: showEditor.value ? 'none' : 'active',
    });
  } else {
    // 同じ seq が先に書かれていれば、サーバーは書かずにその本文の ETag を返す。送った Markdown の
    // ETag とは限らないので入れない（本文は次に使うときに取り直す）
    queryClient.setQueryData(queryKey, { body: markdown, etag: null });
  }
  void queryClient.invalidateQueries({ queryKey: tasksKey.value });
  void queryClient.invalidateQueries({
    queryKey: driveFileRevisionsQueryOptions(props.tenantId, props.fileId).queryKey,
  });
}

const me = computed(() => meQuery.data.value ?? null);
const collab = useDocumentCollab({
  tenantId: () => props.tenantId,
  fileId: () => props.fileId,
  enabled: () => isReady.value,
  user: () => (me.value ? { id: me.value.id, name: me.value.username } : null),
  schemaVersion: SCHEMA_VERSION,
  loadCodec: () => import('@/lib/documents/editor/codec'),
  onFlushed,
});
const session = computed(() => collab.state.value);
const status = computed(() => session.value?.status ?? 'connecting');

/** 一度 synced になったら、切れても（offline・forbidden など）エディタを残す */
const everSynced = ref(false);
watch(status, (value, previous) => {
  if (value === 'synced') everSynced.value = true;
  // 401 を挟まずに利用者が替わると /me が古いままなので、取り直す。未保存が無ければ、
  // 替わった利用者で共同編集を開き直す。元の利用者に戻った後も、取り直した /me を元に戻す
  if (value === 'other-account' || previous === 'other-account') void meQuery.refetch();
});
const showEditor = computed(
  () =>
    everSynced.value &&
    !!session.value &&
    status.value !== 'readonly' &&
    status.value !== 'too-large',
);
// 自分の flush の後に他の人が書いたことは知らされないので、閲覧へ替わるときは必ず取り直す
watch(showEditor, (shown) => {
  if (shown) return;
  void contentQuery.refetch();
  void metaQuery.refetch();
});
const canWrite = computed(() => showEditor.value);
const editorRef = ref<EditorHandle | null>(null);
const selfUser = computed(() => {
  const self = session.value?.participants.find((p) => p.self);
  return self ? { name: self.name, color: self.color } : { name: '', color: '#3b82f6' };
});
const participants = computed(() =>
  (session.value?.participants ?? []).map((p) => ({ name: p.self ? `${p.name}（自分）` : p.name })),
);

const SAVE_LABELS = {
  saved: '保存済み',
  saving: '保存中…',
  unsaved: '未保存の変更があります',
  quota: '保存容量の上限を超えています',
  'body-too-large':
    'このドキュメントは大きすぎて本文に保存できません（共同編集の内容は保たれています）',
} as const;
const STATUS_MESSAGES: Partial<Record<string, string>> = {
  offline: '接続が切れています。つながり次第保存します',
  'signed-out': 'セッションが切れています。サインインし直すと保存します',
  'other-account':
    '別のアカウントでサインインしています。この文書を開いたときのアカウントでサインインし直すと、未保存の変更を保存します',
  forbidden: 'このドキュメントを編集できなくなりました',
  gone: 'このドキュメントは削除されました',
  'too-large': 'このドキュメントは大きすぎて共同編集できません',
  outdated: '画面が古くなりました。再読み込みしてください',
};
const statusMessage = computed(() => STATUS_MESSAGES[status.value] ?? null);
const saveLabel = computed(() =>
  showEditor.value && session.value ? SAVE_LABELS[session.value.saveState] : null,
);

function renderMarkdown(markdown: string) {
  return renderOnServer({
    description: markdown,
    scope: `doc-${props.fileId}`,
    tenant: props.tenantSlug,
    mentions: mentionTable.value,
  }).then((rendered) => rendered.html);
}

// ---- タイトル ----
/**
 * 確定前の入力。無ければ null で、欄はサーバーのタイトルを出す。base は入力を始めたときのタイトルで、
 * 改名が済んだら確定した値にする。続けて打った入力と送信待ちの入力は同じ base を見る
 */
type TitleDraft = { text: string; base: { title: string } };
const titleDraft = shallowRef<TitleDraft | null>(null);
const titleField = computed(() => titleDraft.value?.text ?? title.value);
const titleError = ref<string | null>(null);

// 入力のたびに新しいオブジェクトを作る。送信の後に入力があったかは、同じオブジェクトかどうかで分かる
function onTitleInput(event: Event) {
  const text = (event.target as HTMLInputElement).value;
  titleDraft.value = { text, base: titleDraft.value?.base ?? { title: title.value } };
}

// 改名は 1 つずつ送る。前の応答を処理してから、確定したときの入力を送る
function commitTitle() {
  const sent = titleDraft.value;
  if (sent) {
    enqueueRename(queryClient, `${props.tenantId}/${props.fileId}`, () => sendTitle(sent));
  }
}

/** reject しない（後の改名が送れなくなるため） */
async function sendTitle(sent: TitleDraft) {
  const next = sent.text.trim();
  titleError.value = null;
  const key = metaKey.value;
  // 画面を離れた後は title が更新されないので、今のタイトルはキャッシュから読む
  const current = documentTitle(queryClient.getQueryData(key)?.name ?? '');
  // 入力を始めたときのタイトルに戻しただけなら、その間の他の人の改名を巻き戻さない。
  // 端に空白のあるタイトルもあるので、空白を落とす前の入力とも比べる
  if ([sent.base.title, current].some((name) => name === next || name === sent.text)) {
    if (titleDraft.value === sent) titleDraft.value = null;
    return;
  }
  if (!next) {
    titleError.value = 'タイトルを入力してください';
    return;
  }
  if (Array.from(next).length > MAX_DOCUMENT_TITLE_LENGTH) {
    titleError.value = `タイトルは ${MAX_DOCUMENT_TITLE_LENGTH} 文字以内で入力してください`;
    return;
  }
  const result = await fetchClient
    .PATCH(DRIVE_FILE_PATH, {
      params: { path: { tenant_id: props.tenantId, id: props.fileId } },
      body: { name: documentFileName(next) },
    })
    .catch(() => null);
  if (!result || result.error) {
    titleError.value = 'タイトルを変更できませんでした';
    return;
  }
  queryClient.setQueryData(key, result.data);
  // 応答を待つ間に入力していたら残す。次の確定では、改名した後のタイトルから変えたかを見る
  sent.base.title = documentTitle(result.data.name);
  if (titleDraft.value === sent) titleDraft.value = null;
  // flush の後の取り直しが改名の前の値を持って遅れて届くと、タイトルが戻る。打ち切って取り直す
  void queryClient.invalidateQueries({ queryKey: key });
  void queryClient.invalidateQueries({ queryKey: ['get', DRIVE_FILES_PATH] });
}

function onTitleKeydown(event: KeyboardEvent) {
  if (event.key !== 'Enter' || event.isComposing) return;
  event.preventDefault();
  commitTitle();
}

// ---- 保存と離脱の確認 ----
function onKeydown(event: KeyboardEvent) {
  if (!showEditor.value) return;
  if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 's') {
    event.preventDefault();
    void collab.flushNow();
  }
}

const hasUnsaved = () => bodyUploading.value || collab.hasUnsaved();

function onBeforeUnload(event: BeforeUnloadEvent) {
  if (hasUnsaved()) event.preventDefault();
}

// クライアント遷移（リンク）は beforeunload を通らないので、捕捉段階でリンクの
// クリックを止める。shortcut: ブラウザの戻る（popstate）は止めない。必要になったら
// vike の遷移フックで扱う。編集中の本文のリンク（タスク参照を除く）と本文の外部リンクは
// 新しいタブで開くので聞かない。`target="_blank"` のリンク（セッション切れの帯のサインイン）も
// このタブを離れないので聞かない
function onLinkClick(event: MouseEvent) {
  if (!hasUnsaved()) return;
  const anchor = (event.target as Element | null)?.closest?.<HTMLElement>('a[href]');
  if (!anchor) return;
  if (anchor.getAttribute('target') === '_blank') return;
  if (anchor.isContentEditable && !anchor.classList.contains(EDITOR_TASK_REF_CLASS)) return;
  const external = classifyLink(anchor.getAttribute('href')!, location.href)?.kind === 'external';
  if (external && anchor.closest(`.${KFM_CONTENT_CLASS}`)) return;
  if (window.confirm(LEAVE_CONFIRM)) return;
  event.preventDefault();
  event.stopPropagation();
}

// 未保存があり、まだ保存できる間は、セッション切れの /signin への自動の移動を止める。
// 別のタブでサインインし直せば、送り直しがそのまま通る
let releaseSessionRedirect: (() => void) | undefined;
onMounted(() => {
  window.addEventListener('keydown', onKeydown);
  window.addEventListener('beforeunload', onBeforeUnload);
  window.addEventListener('click', onLinkClick, true);
  releaseSessionRedirect = holdSessionRedirect(() => bodyUploading.value || collab.awaitingSave());
});
onBeforeUnmount(() => {
  releaseSessionRedirect?.();
  window.removeEventListener('keydown', onKeydown);
  window.removeEventListener('beforeunload', onBeforeUnload);
  window.removeEventListener('click', onLinkClick, true);
});

// 担当者候補。タスクの作成と、本文のメンション（`@` の候補と札の名前）に使う
const membersQuery = useAssignableUsersQuery(
  () => props.tenantId,
  () => props.projectId,
);
const mentionCandidates = computed(() => membersQuery.data.value ?? []);
// 札の名前の引き表。本文にメンションがあれば、候補を読み終える（失敗も含む）まで閲覧の描画を待つ
const mentionTable = computed(() => nameTableOf(mentionCandidates.value, {}));
const mentionsReady = computed(
  () => !membersQuery.isPending.value || findMarkers(content.value ?? '').length === 0,
);
// 描画が出るまでの素の表示。メンションの印は ID を含むので `@名` に直す
const plainContent = computed(() =>
  toPlainText(content.value ?? '', (id) => lookup(mentionTable.value, id)),
);

// ---- 本文の描画（閲覧） ----
const renderSource = computed(() => content.value);
// サーバーが先に描いた HTML は名前の表を持たないので、メンションのある本文では使わない
const useInitialHtml = computed(
  () =>
    !!props.initialHtml &&
    props.initialSource === renderSource.value &&
    findMarkers(renderSource.value ?? '').length === 0,
);
const renderedQuery = useQuery(
  computed(() => {
    const text = renderSource.value ?? '';
    return {
      queryKey: [
        'render-description',
        `doc-${props.fileId}`,
        props.tenantSlug,
        text,
        mentionTable.value,
      ] as const,
      queryFn: () =>
        renderOnServer({
          description: text,
          scope: `doc-${props.fileId}`,
          tenant: props.tenantSlug,
          mentions: mentionTable.value,
        }),
      // エディタが出ている間は、保存のたびに描き直さない
      enabled: !!text && !useInitialHtml.value && !showEditor.value && mentionsReady.value,
      staleTime: Infinity,
      gcTime: 5 * 60 * 1000,
      retry: TRANSIENT_FAILURE_RETRIES,
    };
  }),
);
const html = computed(() => {
  if (useInitialHtml.value) return props.initialHtml;
  const rendered = renderedQuery.data.value;
  return rendered && rendered.source === renderSource.value ? rendered.html : null;
});

const bodyElement = useTemplateRef<HTMLElement>('body');
const viewElement = useTemplateRef<HTMLElement>('view');

// 閲覧の本文に、関連タスクの札を付けて目次を作る（v-html で差し替わるたびに付け直す）
const outline = ref<OutlineItem[]>([]);
watch(
  [html, linkedTasks, viewElement],
  async () => {
    await nextTick();
    const root = viewElement.value;
    if (!root) return;
    decorateTaskRefs(root, linkedTasks.value);
    if (!showEditor.value) outline.value = outlineFromElement(root);
  },
  { flush: 'post' },
);

// いま読んでいる見出し。画面の上端から少し下を越えた最後の見出しとする。下端までスクロールしたら、
// 上端に届かない末尾の見出しもあるので、画面に入っている最後の見出しとする。本文の見出しの要素は
// 目次の項目と同じ順に並ぶ（どちらも空の見出しを飛ばす）ので、添字で対応させる
const activeOutline = ref(-1);
let outlineFrame = 0;
let scroller: Element | null = null;
function updateActiveOutline() {
  outlineFrame = 0;
  const headings = Array.from(
    bodyElement.value?.querySelectorAll('h1, h2, h3, h4, h5, h6') ?? [],
  ).filter((heading) => heading.textContent?.trim());
  const atBottom =
    scroller !== null && scroller.scrollTop + scroller.clientHeight >= scroller.scrollHeight - 2;
  const limit = atBottom ? window.innerHeight : 96;
  let active = headings.length > 0 ? 0 : -1;
  for (const [index, heading] of headings.entries()) {
    if (heading.getBoundingClientRect().top > limit) break;
    active = index;
  }
  activeOutline.value = active;
}
function scheduleActiveOutline(event?: Event) {
  const target = event?.target;
  if (target instanceof Element) scroller = target;
  else if (target === document) scroller = document.scrollingElement;
  outlineFrame ||= requestAnimationFrame(updateActiveOutline);
}
watch(outline, () => void nextTick(() => scheduleActiveOutline()));
onMounted(() =>
  window.addEventListener('scroll', scheduleActiveOutline, { capture: true, passive: true }),
);
onBeforeUnmount(() => {
  window.removeEventListener('scroll', scheduleActiveOutline, { capture: true });
  cancelAnimationFrame(outlineFrame);
});

function selectOutline(item: OutlineItem) {
  if (showEditor.value) {
    editorRef.value?.scrollTo(item.pos);
    return;
  }
  viewElement.value
    ?.querySelectorAll('h1, h2, h3, h4, h5, h6')
    [item.pos]?.scrollIntoView?.({ block: 'start' });
}

// ---- 変更履歴 ----
const historyOpen = ref(false);
const historyCurrent = ref('');
const historyListQuery = useQuery(
  computed(() => ({
    ...driveFileRevisionsQueryOptions(props.tenantId, props.fileId),
    enabled: historyOpen.value,
  })),
);
const historyRevisions = computed(() =>
  ((historyListQuery.data.value?.revisions ?? []) as FileRevision[]).map((revision) => ({
    id: revision.id,
    at: revision.updated_at,
    by: revision.editors.map((editor) => editor.username).join('、'),
  })),
);
function openHistory() {
  historyCurrent.value = editorRef.value?.getMarkdown() ?? content.value ?? '';
  historyOpen.value = true;
}
function restoreRevision(body: string) {
  editorRef.value?.setMarkdown(body);
  historyOpen.value = false;
}

// ---- 選択範囲からタスクを作る ----
const createTaskOpen = ref(false);
/** 作成ダイアログ（本文の編集器を含む）は初めて開くときに読んで mount する。以後は open で開閉する */
const createTaskMounted = ref(false);
watch(createTaskOpen, (open) => {
  if (open) createTaskMounted.value = true;
});
const createTaskTitle = ref('');
const linkError = ref<string | null>(null);

// ステータスはタスク作成ダイアログでしか使わないので、開くまで取らない
const statusesQuery = useQuery(
  computed(() => ({
    ...apiClient.queryOptions('get', STATUSES_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId } },
    }),
    enabled: createTaskOpen.value,
  })),
);

function openCreateTask() {
  createTaskTitle.value =
    showEditor.value && editorRef.value
      ? editorRef.value.selectionText()
      : selectionTitle(window.getSelection(), bodyElement.value);
  linkError.value = null;
  createTaskOpen.value = true;
}

// 焦点がエディタや入力欄にあるときは効かない（useKeyboardShortcuts の規則）
useKeyboardShortcuts({
  t: () => {
    if (isReady.value) openCreateTask();
  },
});

async function onTaskCreated(task: CreatedTask, { keepOpen }: { keepOpen: boolean }) {
  // 続けて作成するときは開いたままにし、2 件目に選択範囲のタイトルを入れ直さない
  if (keepOpen) createTaskTitle.value = '';
  else createTaskOpen.value = false;
  // null はオフライン・切断で fetch が reject したとき
  const result = await fetchClient
    .POST(ATTACHMENTS_PATH, {
      params: { path: { tenant_id: props.tenantId, project_id: props.projectId, id: task.id } },
      body: { drive_file_id: props.fileId },
    })
    .catch(() => null);
  // 409 は既に結び付いている（本文の参照から付いた等）ので失敗扱いにしない
  if (!result || (result.error && result.response.status !== 409)) {
    // 続けて作成するときはダイアログの裏に出るので、どのタスクが漏れたかをキーで示す
    linkError.value = keepOpen
      ? `タスク ${taskSeqKey(props.projectKey, task.seq_id)} は作成しましたが、このドキュメントに結び付けられませんでした`
      : 'タスクは作成しましたが、このドキュメントに結び付けられませんでした';
  }
  await queryClient.invalidateQueries({ queryKey: tasksKey.value });
}

function taskHref(task: { seq_key: string; project: { key: string } }) {
  return `/${props.tenantSlug}/projects/${task.project.key}/tasks/${task.seq_key}`;
}
</script>

<template>
  <div class="flex flex-col gap-4 px-4 pt-2 pb-10">
    <div v-if="isLoading" class="flex justify-center py-16">
      <Loader2 class="size-6 animate-spin text-muted-foreground" aria-label="読み込み中" />
    </div>
    <LoadErrorState
      v-else-if="isError && !isMetaNotFound"
      message="ドキュメントの読み込みに失敗しました"
      @retry="retryFailed"
    />
    <p
      v-else-if="isMetaNotFound || isNotFound"
      role="alert"
      class="py-16 text-center text-sm text-muted-foreground"
    >
      ドキュメントが見つかりません
    </p>

    <div v-else-if="isReady && meta" class="grid gap-6 lg:grid-cols-[minmax(0,1fr)_16rem]">
      <article class="min-w-0">
        <header class="mt-4 mb-6 flex flex-wrap items-start gap-2">
          <!-- 狭い画面では題を 1 行使い、ボタンは下の行へ回す -->
          <div class="min-w-0 flex-1 basis-full sm:basis-0">
            <!-- 書き込める人は見出しをそのまま書き換えて改名できる（フォーカスが外れたときと Enter で送る）。
                 枠を付けず、閲覧の見出しと同じ大きさで出す -->
            <input
              v-if="canWrite"
              id="document-title"
              aria-label="タイトル"
              autocomplete="off"
              placeholder="無題"
              class="doc-title w-full bg-transparent outline-none placeholder:text-muted-foreground/50"
              :value="titleField"
              @input="onTitleInput"
              @blur="commitTitle"
              @keydown="onTitleKeydown"
            />
            <h1 v-else class="doc-title break-words">{{ title }}</h1>
            <p class="mt-2 flex flex-wrap items-center gap-x-2 text-sm text-muted-foreground">
              <span>
                更新 <time :datetime="meta.updated_at">{{ formatTaskDate(meta.updated_at) }}</time>
              </span>
              <template v-if="saveLabel">
                <span aria-hidden="true">·</span>
                <span role="status" data-save-state>{{ saveLabel }}</span>
              </template>
            </p>
            <p v-if="titleError" role="alert" class="text-sm text-destructive">{{ titleError }}</p>
          </div>
          <AvatarGroup
            v-if="showEditor && participants.length > 0"
            label="開いている人"
            :items="participants"
            :max="5"
            :size="24"
          />
          <Button
            variant="tertiary"
            label="タスクを作成"
            @mousedown.prevent
            @click="openCreateTask"
          >
            <template #icon><ListPlus class="size-4" /></template>
          </Button>
          <Button
            variant="tertiary"
            label="履歴"
            :ariaPressed="historyOpen ? 'true' : 'false'"
            @click="historyOpen ? (historyOpen = false) : openHistory()"
          >
            <template #icon><History class="size-4" /></template>
          </Button>
        </header>
        <p v-if="linkError" role="alert" class="mb-2 text-sm text-destructive">{{ linkError }}</p>
        <p v-if="statusMessage" role="alert" class="mb-2 text-sm text-destructive">
          {{ statusMessage }}
        </p>
        <p
          v-if="metaQuery.isRefetchError.value"
          role="alert"
          class="mb-2 flex flex-wrap items-center gap-2 text-sm text-destructive"
        >
          タイトルと更新日時を最新にできませんでした
          <Button variant="tertiary" label="再試行" @click="retryFailed" />
        </p>
        <p
          v-if="session?.reset"
          role="status"
          class="mb-2 flex flex-wrap items-center gap-2 rounded-md border px-3 py-2 text-sm"
        >
          他の操作で本文が更新されたため、最新の本文を読み込みました
          <Button variant="tertiary" label="閉じる" @click="collab.dismissReset()" />
        </p>

        <!-- 狭い画面では右の欄が本文の下に回るので、目次は本文の上に折りたたんで出す -->
        <DocumentOutline
          v-if="!historyOpen"
          collapsible
          class="mb-4 lg:hidden"
          :items="outline"
          :active="activeOutline"
          @select="selectOutline"
        />
        <DocumentHistory
          v-if="historyOpen"
          :revisions="historyRevisions"
          :list-error="historyListQuery.isError.value"
          :revision-options="(id: string) => driveFileRevisionQueryOptions(tenantId, fileId, id)"
          :current="historyCurrent"
          :can-restore="canWrite && status === 'synced'"
          :render-markdown="renderMarkdown"
          @restore="restoreRevision"
          @close="historyOpen = false"
        />
        <!-- 履歴を見ている間もエディタとセッションは残す（他の人の入力を受け続ける） -->
        <div v-show="!historyOpen" ref="body" data-document-body>
          <DocumentEditor
            v-if="showEditor && session"
            :key="session.generation"
            ref="editorRef"
            :doc="session.doc"
            :awareness="session.awareness"
            :user="selfUser"
            :disabled="status !== 'synced'"
            :upload-file="uploadFile"
            :tenant="tenantSlug"
            :tasks="linkedTasks"
            :render-markdown="renderMarkdown"
            :mention-candidates="mentionCandidates"
            :current-user-id="me?.id ?? null"
            @update:uploading="bodyUploading = $event"
            @outline="outline = $event"
            @create-task="openCreateTask"
          />
          <div v-else ref="view">
            <div v-if="html" class="kfm-content" v-html="html" />
            <p v-else-if="content" class="text-sm whitespace-pre-wrap">{{ plainContent }}</p>
            <p v-else class="text-sm text-muted-foreground">本文はまだありません</p>
          </div>
        </div>
        <TaskRefHoverCard
          v-if="bodyElement"
          :container="bodyElement"
          :tenant-id="tenantId"
          :tenant-display-id="tenantSlug"
        />
      </article>

      <div
        class="flex flex-col gap-6 lg:sticky lg:top-4 lg:max-h-[calc(100vh-2rem)] lg:self-start lg:overflow-y-auto"
      >
        <DocumentOutline
          class="max-lg:hidden"
          :items="outline"
          :active="activeOutline"
          @select="selectOutline"
        />
        <aside aria-labelledby="document-linked-tasks" class="flex flex-col gap-2">
          <h2 id="document-linked-tasks" class="text-sm font-semibold">関連タスク</h2>
          <p v-if="tasksQuery.isPending.value" class="text-xs text-muted-foreground">読み込み中…</p>
          <p v-else-if="tasksQuery.isError.value" class="text-xs text-destructive">
            関連タスクを読み込めませんでした
          </p>
          <p v-else-if="linkedTasks.length === 0" class="text-xs text-muted-foreground">
            本文に KEY-N と書くか「タスクを作成」で結び付きます
          </p>
          <ul v-else class="flex flex-col gap-1">
            <li v-for="task in linkedTasks" :key="task.task_id">
              <a
                :href="taskHref(task)"
                class="flex flex-col gap-0.5 rounded-md px-2 py-1.5 text-sm hover:bg-muted/50"
              >
                <span class="flex items-center gap-1.5">
                  <span class="font-mono text-xs text-muted-foreground">{{ task.seq_key }}</span>
                  <span
                    v-if="task.source === 'manual'"
                    class="rounded bg-muted px-1 text-[10px] text-muted-foreground"
                    title="手動で結び付けたタスク"
                    data-testid="manual-link"
                  >
                    手動
                  </span>
                </span>
                <span class="truncate">{{ task.title }}</span>
                <span class="flex items-center gap-1 text-xs text-muted-foreground">
                  <span
                    class="inline-block size-2 rounded-full"
                    :style="{ backgroundColor: task.status.color }"
                    aria-hidden="true"
                  />
                  {{ task.status.name }}
                </span>
              </a>
            </li>
          </ul>
        </aside>
      </div>
    </div>

    <CreateTaskDialog
      v-if="createTaskMounted"
      v-model:open="createTaskOpen"
      :tenant-id="tenantId"
      :project-id="projectId"
      :project-key="projectKey"
      :statuses="statusesQuery.data.value ?? []"
      :members="membersQuery.data.value"
      :members-loading="membersQuery.isLoading.value"
      :members-error="membersQuery.isError.value && !membersQuery.data.value"
      :initial-title="createTaskTitle"
      @retry-members="membersQuery.refetch()"
      @created="onTaskCreated"
    />
  </div>
</template>

<style>
/* ドキュメントの題。入力欄と閲覧の見出しで同じ大きさにする */
.doc-title {
  font-size: 2.25rem;
  font-weight: 700;
  line-height: 1.2;
  letter-spacing: -0.01em;
}

/* 本文のタスク参照の後ろに付ける、関連タスクの状態と題の札（閲覧とエディタで同じ） */
.doc-task-chip {
  display: inline-flex;
  align-items: center;
  gap: 0.25rem;
  max-width: 16rem;
  margin-inline-start: 0.25rem;
  padding: 0 0.375rem;
  border-radius: 9999px;
  background: var(--muted, rgb(0 0 0 / 0.05));
  color: var(--muted-foreground, #666);
  font-size: 0.75em;
  line-height: 1.6;
  vertical-align: baseline;
  user-select: none;
}

.doc-task-chip__dot {
  flex: none;
  width: 0.5rem;
  height: 0.5rem;
  border-radius: 9999px;
}

.doc-task-chip__title {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
</style>
