---
title: 設計の記録
description: 認可・認証・検索・Redis・共同編集・外部の forge との連携について、判断の理由と比較した案を残すページ
updated: 2026-12-29
sidebar:
  group:
    label: 設計の記録
  order: 30
---

判断の理由と比較した案を残すページをまとめた群である。現在の API の形と振る舞いの定義元は機能の仕様である。

- 認可は[テナントとプロジェクトの認可](/dev/design/tenant-project-authz)と[個人アクセストークンの認可](/dev/design/personal-access-tokens-authz)に書く
- 認証メールとワーカーは[メール認証のフロー](/dev/design/email-verification-flow)、リセットは[パスワードリセットのフロー](/dev/design/password-reset-flow)に書く
- 検索は[タスクの類似検索](/dev/design/task-similarity-search)、Redis の扱いは [Redis の信頼境界](/dev/design/redis-trust-boundary)に書く
- タスクの変更を画面へ伝える仕組みは[プロジェクトのイベント](/dev/design/project-events)に書く
- タスクの出来事と副作用の振り分けは[ドメインイベント](/dev/design/domain-events)に書く
- ドキュメントの同時編集と版は[ドキュメントの共同編集](/dev/design/document-collab)に書く
- BOT アカウントの認証と管理は[テナント BOT の認証と管理](/dev/design/tenant-bots)に書く
- GitLab（gitlab.com と self-hosted）との連携は [GitLab 連携の設計](/dev/design/gitlab-integration)に書く
- 認証と組織の管理をプロダクトから切り出す基盤の決定と理由は [Koyori Hub](/dev/design/koyori-hub)に書く。Hub とプロダクトの間の契約は [Koyori Hub の仕様](/dev/features/hub)に書く
