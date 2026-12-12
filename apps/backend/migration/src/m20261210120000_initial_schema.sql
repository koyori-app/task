CREATE TABLE audit_logs (
    id uuid NOT NULL,
    actor_id uuid,
    actor_type character varying NOT NULL,
    action character varying NOT NULL,
    resource_type character varying NOT NULL,
    resource_id character varying NOT NULL,
    tenant_id uuid,
    metadata jsonb,
    ip_address character varying(45),
    user_agent character varying,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE device_tokens (
    id uuid NOT NULL,
    user_id uuid NOT NULL,
    name character varying NOT NULL,
    token_hash character varying NOT NULL,
    token_last_four character varying NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    last_used_at timestamp with time zone,
    revoked_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE drive_file_collab (
    file_id uuid NOT NULL,
    epoch uuid NOT NULL,
    schema integer NOT NULL,
    state bytea NOT NULL,
    seq bigint DEFAULT 0 NOT NULL,
    flushed_seq bigint DEFAULT 0 NOT NULL,
    pending_bytes bigint DEFAULT 0 NOT NULL,
    editor_ids jsonb DEFAULT '[]'::jsonb NOT NULL,
    revision_id uuid,
    created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL
);

CREATE TABLE drive_file_collab_updates (
    file_id uuid NOT NULL,
    seq bigint NOT NULL,
    update bytea NOT NULL
);

CREATE TABLE drive_file_revisions (
    id uuid NOT NULL,
    file_id uuid NOT NULL,
    body text NOT NULL,
    editor_ids jsonb NOT NULL,
    created_at timestamp with time zone NOT NULL,
    updated_at timestamp with time zone NOT NULL
);

CREATE TABLE drive_file_sections (
    id uuid NOT NULL,
    drive_file_id uuid NOT NULL,
    "position" integer NOT NULL,
    heading_path character varying[] NOT NULL,
    body text NOT NULL
);

CREATE TABLE drive_files (
    id uuid NOT NULL,
    name character varying NOT NULL,
    size bigint NOT NULL,
    mime_type character varying NOT NULL,
    storage_type character varying(16) NOT NULL,
    storage_key character varying NOT NULL,
    tenant_id uuid NOT NULL,
    project_id uuid,
    uploader_id uuid NOT NULL,
    folder_id uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    content_hash character varying(64),
    CONSTRAINT drive_files_project_folder_check CHECK (((project_id IS NULL) OR (folder_id IS NOT NULL)))
);

CREATE TABLE drive_folder_shares (
    id uuid NOT NULL,
    folder_id uuid NOT NULL,
    shared_with_user_id uuid,
    share_token character varying,
    permission character varying(16) NOT NULL,
    created_by uuid NOT NULL,
    expires_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT drive_folder_shares_xor_check CHECK (((((shared_with_user_id IS NOT NULL))::integer + ((share_token IS NOT NULL))::integer) = 1))
);

CREATE TABLE drive_folders (
    id uuid NOT NULL,
    name character varying NOT NULL,
    parent_id uuid,
    tenant_id uuid NOT NULL,
    project_id uuid,
    created_by uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE forge_branch_links (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    task_id uuid NOT NULL,
    host character varying NOT NULL,
    host_url character varying NOT NULL,
    repo_owner character varying NOT NULL,
    repo_name character varying NOT NULL,
    branch character varying NOT NULL,
    html_url character varying NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE forge_commit_links (
    commit_id uuid NOT NULL,
    task_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE forge_commits (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    host character varying NOT NULL,
    host_url character varying NOT NULL,
    repo_owner character varying NOT NULL,
    repo_name character varying NOT NULL,
    sha character varying(64) NOT NULL,
    message text NOT NULL,
    author_handle character varying DEFAULT ''::character varying NOT NULL,
    author_name character varying NOT NULL,
    committed_at timestamp with time zone NOT NULL,
    html_url character varying NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE forge_integrations (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    installation_id bigint,
    repo_owner character varying NOT NULL,
    repo_name character varying NOT NULL,
    access_token_enc text,
    token_expires_at timestamp with time zone,
    created_by uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    host character varying NOT NULL,
    host_url character varying NOT NULL,
    repo_id bigint,
    webhook_id bigint,
    webhook_secret_enc text,
    CONSTRAINT forge_integrations_host_shape_check CHECK (((((host)::text = 'github'::text) AND ((host_url)::text = 'https://github.com'::text) AND (installation_id IS NOT NULL) AND (access_token_enc IS NOT NULL) AND (token_expires_at IS NOT NULL) AND (webhook_id IS NULL) AND (webhook_secret_enc IS NULL)) OR (((host)::text = 'forgejo'::text) AND (installation_id IS NULL) AND (access_token_enc IS NULL) AND (token_expires_at IS NULL) AND (repo_id IS NOT NULL) AND (webhook_id IS NOT NULL) AND (webhook_secret_enc IS NOT NULL)) OR (((host)::text = 'gitlab'::text) AND ((host_url)::text <> ''::text) AND (installation_id IS NULL) AND (access_token_enc IS NULL) AND (token_expires_at IS NULL) AND (repo_id IS NOT NULL) AND (webhook_id IS NOT NULL) AND (webhook_secret_enc IS NOT NULL))))
);

CREATE TABLE forge_pull_request_commits (
    pull_request_id uuid NOT NULL,
    commit_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE forge_pull_request_links (
    pull_request_id uuid NOT NULL,
    task_id uuid NOT NULL,
    closes boolean DEFAULT false NOT NULL,
    source character varying NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE forge_pull_request_roles (
    pull_request_id uuid NOT NULL,
    task_id uuid NOT NULL,
    role character varying NOT NULL,
    set_by uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE forge_pull_requests (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    host character varying NOT NULL,
    host_url character varying NOT NULL,
    repo_owner character varying NOT NULL,
    repo_name character varying NOT NULL,
    number integer NOT NULL,
    title character varying DEFAULT ''::character varying NOT NULL,
    author_handle character varying DEFAULT ''::character varying NOT NULL,
    state character varying DEFAULT 'unknown'::character varying NOT NULL,
    head_sha character varying(64),
    html_url character varying DEFAULT ''::character varying NOT NULL,
    merged_at timestamp with time zone,
    host_updated_at timestamp with time zone,
    merge_effects_processed_at timestamp with time zone,
    merge_effects_acknowledged_by uuid,
    commits_complete boolean DEFAULT false NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    head_branch character varying,
    head_repo_owner character varying,
    head_repo_name character varying,
    draft boolean
);

CREATE TABLE forge_webhook_deliveries (
    id uuid NOT NULL,
    host character varying NOT NULL,
    host_url character varying NOT NULL,
    delivery_id character varying NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE github_issue_links (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    integration_id uuid NOT NULL,
    task_id uuid NOT NULL,
    github_number integer NOT NULL,
    synced_hash character varying NOT NULL,
    github_updated_at timestamp with time zone NOT NULL,
    pending_push boolean DEFAULT false NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    github_state character varying DEFAULT 'unknown'::character varying NOT NULL,
    last_synced_at timestamp with time zone
);

CREATE TABLE labels (
    id uuid NOT NULL,
    name character varying NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    color character varying NOT NULL,
    icon_url text,
    project_id uuid,
    icon_emoji character varying
);

CREATE TABLE milestones (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    name character varying(255) NOT NULL,
    description text,
    due_date date NOT NULL,
    created_by uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE notification_settings (
    user_id uuid NOT NULL,
    project_id uuid NOT NULL,
    email_events character varying[] DEFAULT '{}'::character varying[] NOT NULL,
    in_app_events character varying[] DEFAULT '{assigned,mentioned,status_changed,deadline_soon,comment_added,pr_merged}'::character varying[] NOT NULL
);

CREATE TABLE notifications (
    id uuid NOT NULL,
    user_id uuid NOT NULL,
    task_id uuid,
    notification_type character varying NOT NULL,
    payload jsonb NOT NULL,
    read_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    project_id uuid,
    email_queued_at timestamp with time zone,
    emailed_at timestamp with time zone,
    email_attempts smallint DEFAULT 0 NOT NULL
);

CREATE TABLE oauth_connections (
    id uuid NOT NULL,
    user_id uuid NOT NULL,
    provider character varying NOT NULL,
    provider_user_id character varying NOT NULL,
    provider_email character varying,
    instance_url character varying,
    access_token_enc text,
    refresh_token_enc text,
    token_expires_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    provider_login character varying
);

CREATE TABLE oauth_tokens (
    id uuid NOT NULL,
    grant_id uuid NOT NULL,
    kind character varying NOT NULL,
    token_hash character varying NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    consumed_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE passkeys (
    id uuid NOT NULL,
    user_id uuid NOT NULL,
    credential_id bytea NOT NULL,
    public_key bytea NOT NULL,
    aaguid bytea,
    sign_count bigint DEFAULT 0 NOT NULL,
    name character varying(255) NOT NULL,
    last_used_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE personal_token_tenants (
    token_id uuid NOT NULL,
    tenant_id uuid NOT NULL
);

CREATE TABLE personal_tokens (
    id uuid NOT NULL,
    name character varying NOT NULL,
    token_last_four character varying NOT NULL,
    token_hash character varying NOT NULL,
    expires_at timestamp with time zone,
    last_used_at timestamp with time zone,
    revoked boolean DEFAULT false NOT NULL,
    user_id uuid NOT NULL,
    scopes jsonb DEFAULT '[]'::jsonb NOT NULL,
    allowed_project_ids jsonb,
    oauth_client_id character varying
);

CREATE TABLE project_custom_fields (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    name character varying(100) NOT NULL,
    field_type character varying NOT NULL,
    options jsonb,
    is_required boolean DEFAULT false NOT NULL,
    "position" smallint NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT project_custom_fields_field_type_check CHECK ((field_type IN ('text', 'number', 'select', 'date', 'url', 'checkbox')))
);

CREATE TABLE project_members (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    user_id uuid NOT NULL,
    role character varying NOT NULL,
    CONSTRAINT project_members_role_check CHECK ((role IN ('Admin', 'Member', 'Viewer')))
);

CREATE TABLE project_statuses (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    name character varying(100) NOT NULL,
    color character varying(7) NOT NULL,
    "position" smallint NOT NULL,
    is_default boolean DEFAULT false NOT NULL,
    is_done_state boolean DEFAULT false NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    is_default_done boolean DEFAULT false NOT NULL,
    is_review_state boolean DEFAULT false NOT NULL,
    is_in_progress_state boolean DEFAULT false NOT NULL
);

CREATE TABLE project_task_counters (
    project_id uuid NOT NULL,
    last_seq integer DEFAULT 0 NOT NULL
);

CREATE TABLE project_task_types (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    name character varying(100) NOT NULL,
    color character varying(7) NOT NULL,
    "position" smallint DEFAULT 0 NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE project_task_views (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    created_by uuid NOT NULL,
    name character varying(100) NOT NULL,
    is_shared boolean DEFAULT false NOT NULL,
    filters jsonb DEFAULT '{}'::jsonb NOT NULL,
    sort jsonb DEFAULT '{}'::jsonb NOT NULL,
    view_type character varying DEFAULT 'list'::character varying NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE projects (
    id uuid NOT NULL,
    name character varying NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    tenant_id uuid NOT NULL,
    icon_emoji character varying,
    icon_url character varying,
    key character varying(10) NOT NULL,
    is_personal boolean DEFAULT false NOT NULL,
    personal_owner_id uuid,
    inherit_tenant_members boolean DEFAULT true NOT NULL,
    icon_storage_key text,
    CONSTRAINT projects_key_format CHECK (((key)::text ~ '^[A-Z][A-Z0-9]{1,9}$'::text))
);

CREATE TABLE reactions (
    id uuid NOT NULL,
    task_id uuid NOT NULL,
    target_type text NOT NULL,
    target_id uuid NOT NULL,
    user_id uuid NOT NULL,
    emoji text NOT NULL,
    created_at timestamp with time zone NOT NULL
);

CREATE TABLE recovery_codes (
    id uuid NOT NULL,
    user_id uuid NOT NULL,
    code_hash character varying NOT NULL,
    used_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE review_finding_edits (
    id uuid NOT NULL,
    finding_id uuid NOT NULL,
    edit_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    field character varying NOT NULL,
    before_value text,
    after_value text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT review_finding_edits_field_check CHECK ((field IN ('title', 'body', 'file', 'line')))
);

CREATE TABLE review_finding_transitions (
    id uuid NOT NULL,
    finding_id uuid NOT NULL,
    actor_id uuid NOT NULL,
    from_state character varying,
    to_state character varying NOT NULL,
    note text,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE review_findings (
    id uuid NOT NULL,
    review_id uuid NOT NULL,
    severity character varying NOT NULL,
    title character varying NOT NULL,
    body text NOT NULL,
    file character varying,
    line integer,
    state character varying NOT NULL,
    deferred_task_id uuid,
    fixed_by uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    carried_from_finding_id uuid,
    carried_root_finding_id uuid,
    edited_at timestamp with time zone
);

CREATE TABLE reviews (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    integration_id uuid,
    repo_owner character varying DEFAULT ''::character varying NOT NULL,
    repo_name character varying DEFAULT ''::character varying NOT NULL,
    pr_number integer NOT NULL,
    round integer NOT NULL,
    head_sha character varying NOT NULL,
    reviewer_id uuid NOT NULL,
    summary text DEFAULT ''::text NOT NULL,
    pr_title character varying,
    pr_author character varying,
    pr_head_sha character varying,
    pr_head_checked_at timestamp with time zone,
    summary_comment_id bigint,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    carried_from_review_id uuid,
    carried_by uuid,
    host character varying NOT NULL,
    host_url character varying NOT NULL
);

CREATE TABLE sprints (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    name character varying(255) NOT NULL,
    goal text,
    start_date date NOT NULL,
    end_date date NOT NULL,
    status character varying DEFAULT 'planning'::character varying NOT NULL,
    created_by uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT sprints_check CHECK ((start_date <= end_date)),
    CONSTRAINT sprints_status_check CHECK ((status IN ('planning', 'active', 'completed')))
);

CREATE TABLE system_settings (
    singleton boolean DEFAULT true NOT NULL,
    user_registration_enabled boolean DEFAULT true NOT NULL,
    drive_default_quota_mb bigint DEFAULT 10240 NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    drive_system_max_quota_mb bigint DEFAULT 102400 NOT NULL,
    CONSTRAINT system_settings_singleton_check CHECK ((singleton = true))
);

CREATE TABLE task_activities (
    id uuid NOT NULL,
    task_id uuid NOT NULL,
    user_id uuid,
    event_type character varying NOT NULL,
    payload jsonb NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    dedupe_key character varying
);

CREATE TABLE task_assignees (
    id uuid NOT NULL,
    task_id uuid NOT NULL,
    user_id uuid NOT NULL,
    role character varying DEFAULT 'secondary'::character varying NOT NULL,
    assigned_at timestamp with time zone DEFAULT now() NOT NULL,
    completed_at timestamp with time zone
);

CREATE TABLE task_attachments (
    id uuid NOT NULL,
    task_id uuid NOT NULL,
    drive_file_id uuid NOT NULL,
    created_by uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    source character varying(16) DEFAULT 'manual'::character varying NOT NULL
);

CREATE TABLE task_comments (
    id uuid NOT NULL,
    task_id uuid NOT NULL,
    user_id uuid NOT NULL,
    body text NOT NULL,
    parent_comment_id uuid,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    deleted_at timestamp with time zone
);

CREATE TABLE task_custom_field_values (
    task_id uuid NOT NULL,
    field_id uuid NOT NULL,
    value text
);

CREATE TABLE task_description_revisions (
    id uuid NOT NULL,
    task_id uuid NOT NULL,
    body text NOT NULL,
    editor_id uuid,
    created_at timestamp with time zone NOT NULL
);

CREATE TABLE task_labels (
    task_id uuid NOT NULL,
    label_id uuid NOT NULL
);

CREATE TABLE task_relations (
    id uuid NOT NULL,
    blocker_task_id uuid NOT NULL,
    blocked_task_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT task_relations_check CHECK ((blocker_task_id <> blocked_task_id))
);

CREATE TABLE task_timers (
    task_id uuid NOT NULL,
    user_id uuid NOT NULL,
    started_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE task_watchers (
    task_id uuid NOT NULL,
    user_id uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE tasks (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    seq_id integer NOT NULL,
    title character varying(255) NOT NULL,
    description text,
    status_id uuid NOT NULL,
    priority character varying DEFAULT 'medium'::character varying NOT NULL,
    progress_pct smallint DEFAULT 0 NOT NULL,
    parent_task_id uuid,
    milestone_id uuid,
    soft_deadline timestamp with time zone,
    hard_deadline timestamp with time zone,
    estimated_minutes integer,
    is_archived boolean DEFAULT false NOT NULL,
    created_by uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    updated_at timestamp with time zone DEFAULT now() NOT NULL,
    deleted_at timestamp with time zone,
    sprint_id uuid,
    completed_at timestamp with time zone,
    search_vector tsvector GENERATED ALWAYS AS (to_tsvector('simple'::regconfig, (((COALESCE(title, ''::character varying))::text || ' '::text) || COALESCE(description, ''::text)))) STORED,
    planned_start_on date,
    require_all_assignees_done boolean DEFAULT false NOT NULL,
    task_type_id uuid,
    CONSTRAINT soft_before_hard CHECK (((soft_deadline IS NULL) OR (hard_deadline IS NULL) OR (soft_deadline <= hard_deadline))),
    CONSTRAINT tasks_estimated_minutes_check CHECK ((estimated_minutes > 0)),
    CONSTRAINT tasks_progress_pct_check CHECK (((progress_pct >= 0) AND (progress_pct <= 100)))
);

CREATE TABLE tenant_invitations (
    id uuid NOT NULL,
    tenant_id uuid NOT NULL,
    email character varying NOT NULL,
    role character varying(255) NOT NULL,
    generation integer DEFAULT 0 NOT NULL,
    invited_by uuid NOT NULL,
    expires_at timestamp with time zone NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE tenant_members (
    id uuid NOT NULL,
    tenant_id uuid NOT NULL,
    user_id uuid NOT NULL,
    role character varying NOT NULL,
    department text,
    "position" text,
    team text,
    CONSTRAINT tenant_members_role_check CHECK ((role IN ('Admin', 'Member', 'Viewer')))
);

CREATE TABLE tenants (
    id uuid NOT NULL,
    display_id character varying NOT NULL,
    name character varying NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    icon_url text DEFAULT ''::text NOT NULL,
    owner_id uuid NOT NULL,
    drive_quota_bytes bigint,
    require_2fa boolean DEFAULT false NOT NULL,
    icon_emoji character varying,
    owner_department text,
    owner_position text,
    owner_team text,
    icon_storage_key text
);

CREATE TABLE time_logs (
    id uuid NOT NULL,
    task_id uuid NOT NULL,
    user_id uuid NOT NULL,
    logged_minutes integer NOT NULL,
    logged_at date NOT NULL,
    note text,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT time_logs_logged_minutes_check CHECK ((logged_minutes > 0))
);

CREATE TABLE totp_credentials (
    user_id uuid NOT NULL,
    secret_enc text NOT NULL,
    is_verified boolean DEFAULT false NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE users (
    id uuid NOT NULL,
    username character varying NOT NULL,
    bio text,
    avatar_url text,
    email character varying NOT NULL,
    email_verified boolean DEFAULT false NOT NULL,
    password_hash character varying,
    is_admin boolean DEFAULT false NOT NULL,
    is_suspended boolean DEFAULT false NOT NULL,
    sessions_revoked_at timestamp with time zone,
    totp_enabled boolean DEFAULT false NOT NULL,
    avatar_storage_key text,
    account_kind text DEFAULT 'human'::text NOT NULL,
    bot_tenant_id uuid,
    developer_mode boolean DEFAULT false NOT NULL,
    CONSTRAINT users_account_kind_check CHECK ((((account_kind = 'human'::text) AND (bot_tenant_id IS NULL)) OR ((account_kind = 'bot'::text) AND (bot_tenant_id IS NOT NULL) AND ((email)::text = ((id)::text || '@bots.task.invalid'::text)) AND (password_hash IS NULL) AND (NOT totp_enabled) AND (NOT is_admin))))
);

CREATE TABLE webhook_deliveries (
    id uuid NOT NULL,
    webhook_id uuid NOT NULL,
    event character varying NOT NULL,
    payload jsonb NOT NULL,
    status_code integer,
    attempt smallint DEFAULT 0 NOT NULL,
    next_attempt_at timestamp with time zone,
    last_error text,
    delivered_at timestamp with time zone,
    created_at timestamp with time zone DEFAULT now() NOT NULL
);

CREATE TABLE webhooks (
    id uuid NOT NULL,
    project_id uuid NOT NULL,
    url character varying(2048) NOT NULL,
    secret_enc character varying NOT NULL,
    events character varying[] NOT NULL,
    format character varying DEFAULT 'json'::character varying NOT NULL,
    is_active boolean DEFAULT true NOT NULL,
    failure_streak smallint DEFAULT 0 NOT NULL,
    created_by uuid NOT NULL,
    created_at timestamp with time zone DEFAULT now() NOT NULL,
    CONSTRAINT chk_webhooks_format CHECK ((format IN ('json', 'discord')))
);

ALTER TABLE ONLY audit_logs
    ADD CONSTRAINT audit_logs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY device_tokens
    ADD CONSTRAINT device_tokens_pkey PRIMARY KEY (id);

ALTER TABLE ONLY device_tokens
    ADD CONSTRAINT device_tokens_token_hash_key UNIQUE (token_hash);

ALTER TABLE ONLY drive_file_collab
    ADD CONSTRAINT drive_file_collab_pkey PRIMARY KEY (file_id);

ALTER TABLE ONLY drive_file_collab_updates
    ADD CONSTRAINT drive_file_collab_updates_pkey PRIMARY KEY (file_id, seq);

ALTER TABLE ONLY drive_file_revisions
    ADD CONSTRAINT drive_file_revisions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY drive_file_sections
    ADD CONSTRAINT drive_file_sections_drive_file_id_position_key UNIQUE (drive_file_id, "position");

ALTER TABLE ONLY drive_file_sections
    ADD CONSTRAINT drive_file_sections_pkey PRIMARY KEY (id);

ALTER TABLE ONLY drive_files
    ADD CONSTRAINT drive_files_pkey PRIMARY KEY (id);

ALTER TABLE ONLY drive_folder_shares
    ADD CONSTRAINT drive_folder_shares_pkey PRIMARY KEY (id);

ALTER TABLE ONLY drive_folder_shares
    ADD CONSTRAINT drive_folder_shares_share_token_key UNIQUE (share_token);

ALTER TABLE ONLY drive_folders
    ADD CONSTRAINT drive_folders_pkey PRIMARY KEY (id);

ALTER TABLE ONLY forge_branch_links
    ADD CONSTRAINT forge_branch_links_pkey PRIMARY KEY (id);

ALTER TABLE ONLY forge_commit_links
    ADD CONSTRAINT forge_commit_links_pkey PRIMARY KEY (commit_id, task_id);

ALTER TABLE ONLY forge_commits
    ADD CONSTRAINT forge_commits_pkey PRIMARY KEY (id);

ALTER TABLE ONLY forge_integrations
    ADD CONSTRAINT forge_integrations_pkey PRIMARY KEY (id);

ALTER TABLE ONLY forge_integrations
    ADD CONSTRAINT forge_integrations_project_id_key UNIQUE (project_id);

ALTER TABLE ONLY forge_pull_request_commits
    ADD CONSTRAINT forge_pull_request_commits_pkey PRIMARY KEY (pull_request_id, commit_id);

ALTER TABLE ONLY forge_pull_request_links
    ADD CONSTRAINT forge_pull_request_links_pkey PRIMARY KEY (pull_request_id, task_id, source);

ALTER TABLE ONLY forge_pull_request_roles
    ADD CONSTRAINT forge_pull_request_roles_pkey PRIMARY KEY (pull_request_id, task_id);

ALTER TABLE ONLY forge_pull_requests
    ADD CONSTRAINT forge_pull_requests_pkey PRIMARY KEY (id);

ALTER TABLE ONLY forge_webhook_deliveries
    ADD CONSTRAINT forge_webhook_deliveries_pkey PRIMARY KEY (id);

ALTER TABLE ONLY github_issue_links
    ADD CONSTRAINT github_issue_links_pkey PRIMARY KEY (id);

ALTER TABLE ONLY github_issue_links
    ADD CONSTRAINT github_issue_links_project_id_github_number_key UNIQUE (project_id, github_number);

ALTER TABLE ONLY github_issue_links
    ADD CONSTRAINT github_issue_links_task_id_key UNIQUE (task_id);

ALTER TABLE ONLY labels
    ADD CONSTRAINT labels_pkey PRIMARY KEY (id);

ALTER TABLE ONLY milestones
    ADD CONSTRAINT milestones_pkey PRIMARY KEY (id);

ALTER TABLE ONLY notification_settings
    ADD CONSTRAINT notification_settings_pkey PRIMARY KEY (user_id, project_id);

ALTER TABLE ONLY notifications
    ADD CONSTRAINT notifications_pkey PRIMARY KEY (id);

ALTER TABLE ONLY oauth_connections
    ADD CONSTRAINT oauth_connections_pkey PRIMARY KEY (id);

ALTER TABLE ONLY oauth_connections
    ADD CONSTRAINT oauth_connections_provider_provider_user_id_instance_url_key UNIQUE NULLS NOT DISTINCT (provider, provider_user_id, instance_url);

ALTER TABLE ONLY oauth_tokens
    ADD CONSTRAINT oauth_tokens_pkey PRIMARY KEY (id);

ALTER TABLE ONLY oauth_tokens
    ADD CONSTRAINT oauth_tokens_token_hash_key UNIQUE (token_hash);

ALTER TABLE ONLY passkeys
    ADD CONSTRAINT passkeys_credential_id_key UNIQUE (credential_id);

ALTER TABLE ONLY passkeys
    ADD CONSTRAINT passkeys_pkey PRIMARY KEY (id);

ALTER TABLE ONLY personal_token_tenants
    ADD CONSTRAINT personal_token_tenants_pkey PRIMARY KEY (token_id, tenant_id);

ALTER TABLE ONLY personal_tokens
    ADD CONSTRAINT personal_tokens_pkey PRIMARY KEY (id);

ALTER TABLE ONLY project_custom_fields
    ADD CONSTRAINT project_custom_fields_pkey PRIMARY KEY (id);

ALTER TABLE ONLY project_custom_fields
    ADD CONSTRAINT project_custom_fields_project_id_name_key UNIQUE (project_id, name);

ALTER TABLE ONLY project_members
    ADD CONSTRAINT project_members_pkey PRIMARY KEY (id);

ALTER TABLE ONLY project_members
    ADD CONSTRAINT project_members_project_id_user_id_key UNIQUE (project_id, user_id);

ALTER TABLE ONLY project_statuses
    ADD CONSTRAINT project_statuses_pkey PRIMARY KEY (id);

ALTER TABLE ONLY project_statuses
    ADD CONSTRAINT project_statuses_project_id_name_key UNIQUE (project_id, name);

ALTER TABLE ONLY project_task_counters
    ADD CONSTRAINT project_task_counters_pkey PRIMARY KEY (project_id);

ALTER TABLE ONLY project_task_types
    ADD CONSTRAINT project_task_types_pkey PRIMARY KEY (id);

ALTER TABLE ONLY project_task_types
    ADD CONSTRAINT project_task_types_project_id_name_key UNIQUE (project_id, name);

ALTER TABLE ONLY project_task_views
    ADD CONSTRAINT project_task_views_pkey PRIMARY KEY (id);

ALTER TABLE ONLY projects
    ADD CONSTRAINT projects_pkey PRIMARY KEY (id);

ALTER TABLE ONLY reactions
    ADD CONSTRAINT reactions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY reactions
    ADD CONSTRAINT reactions_target_type_target_id_user_id_emoji_key UNIQUE (target_type, target_id, user_id, emoji);

ALTER TABLE ONLY recovery_codes
    ADD CONSTRAINT recovery_codes_pkey PRIMARY KEY (id);

ALTER TABLE ONLY review_finding_edits
    ADD CONSTRAINT review_finding_edits_pkey PRIMARY KEY (id);

ALTER TABLE ONLY review_finding_transitions
    ADD CONSTRAINT review_finding_transitions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY review_findings
    ADD CONSTRAINT review_findings_pkey PRIMARY KEY (id);

ALTER TABLE ONLY reviews
    ADD CONSTRAINT reviews_pkey PRIMARY KEY (id);

ALTER TABLE ONLY reviews
    ADD CONSTRAINT reviews_project_repo_pr_round_host_key UNIQUE (project_id, repo_owner, repo_name, pr_number, round, host, host_url);

ALTER TABLE ONLY sprints
    ADD CONSTRAINT sprints_pkey PRIMARY KEY (id);

ALTER TABLE ONLY system_settings
    ADD CONSTRAINT system_settings_pkey PRIMARY KEY (singleton);

ALTER TABLE ONLY task_activities
    ADD CONSTRAINT task_activities_dedupe_key_key UNIQUE (dedupe_key);

ALTER TABLE ONLY task_activities
    ADD CONSTRAINT task_activities_pkey PRIMARY KEY (id);

ALTER TABLE ONLY task_assignees
    ADD CONSTRAINT task_assignees_pkey PRIMARY KEY (id);

ALTER TABLE ONLY task_attachments
    ADD CONSTRAINT task_attachments_pkey PRIMARY KEY (id);

ALTER TABLE ONLY task_attachments
    ADD CONSTRAINT task_attachments_task_id_drive_file_id_key UNIQUE (task_id, drive_file_id);

ALTER TABLE ONLY task_comments
    ADD CONSTRAINT task_comments_pkey PRIMARY KEY (id);

ALTER TABLE ONLY task_custom_field_values
    ADD CONSTRAINT task_custom_field_values_pkey PRIMARY KEY (task_id, field_id);

ALTER TABLE ONLY task_description_revisions
    ADD CONSTRAINT task_description_revisions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY task_labels
    ADD CONSTRAINT task_labels_pkey PRIMARY KEY (task_id, label_id);

ALTER TABLE ONLY task_relations
    ADD CONSTRAINT task_relations_blocker_task_id_blocked_task_id_key UNIQUE (blocker_task_id, blocked_task_id);

ALTER TABLE ONLY task_relations
    ADD CONSTRAINT task_relations_pkey PRIMARY KEY (id);

ALTER TABLE ONLY task_timers
    ADD CONSTRAINT task_timers_pkey PRIMARY KEY (task_id, user_id);

ALTER TABLE ONLY task_watchers
    ADD CONSTRAINT task_watchers_pkey PRIMARY KEY (task_id, user_id);

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_pkey PRIMARY KEY (id);

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_project_id_seq_id_key UNIQUE (project_id, seq_id);

ALTER TABLE ONLY tenant_invitations
    ADD CONSTRAINT tenant_invitations_pkey PRIMARY KEY (id);

ALTER TABLE ONLY tenant_invitations
    ADD CONSTRAINT tenant_invitations_tenant_id_email_key UNIQUE (tenant_id, email);

ALTER TABLE ONLY tenant_members
    ADD CONSTRAINT tenant_members_pkey PRIMARY KEY (id);

ALTER TABLE ONLY tenant_members
    ADD CONSTRAINT tenant_members_tenant_id_user_id_key UNIQUE (tenant_id, user_id);

ALTER TABLE ONLY tenants
    ADD CONSTRAINT tenants_display_id_key UNIQUE (display_id);

ALTER TABLE ONLY tenants
    ADD CONSTRAINT tenants_pkey PRIMARY KEY (id);

ALTER TABLE ONLY time_logs
    ADD CONSTRAINT time_logs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY totp_credentials
    ADD CONSTRAINT totp_credentials_pkey PRIMARY KEY (user_id);

ALTER TABLE ONLY forge_branch_links
    ADD CONSTRAINT uq_forge_branch_links_task_branch UNIQUE (task_id, host, host_url, repo_owner, repo_name, branch);

ALTER TABLE ONLY forge_commits
    ADD CONSTRAINT uq_forge_commits_repo_sha UNIQUE (project_id, host, host_url, repo_owner, repo_name, sha);

ALTER TABLE ONLY forge_pull_requests
    ADD CONSTRAINT uq_forge_pull_requests_repo_number UNIQUE (project_id, host, host_url, repo_owner, repo_name, number);

ALTER TABLE ONLY forge_webhook_deliveries
    ADD CONSTRAINT uq_forge_webhook_deliveries_delivery UNIQUE (host, host_url, delivery_id);

ALTER TABLE ONLY users
    ADD CONSTRAINT users_email_key UNIQUE (email);

ALTER TABLE ONLY users
    ADD CONSTRAINT users_pkey PRIMARY KEY (id);

ALTER TABLE ONLY webhook_deliveries
    ADD CONSTRAINT webhook_deliveries_pkey PRIMARY KEY (id);

ALTER TABLE ONLY webhooks
    ADD CONSTRAINT webhooks_pkey PRIMARY KEY (id);

CREATE INDEX idx_activities_task ON task_activities USING btree (task_id, created_at DESC);

CREATE INDEX idx_audit_logs_action ON audit_logs USING btree (action);

CREATE INDEX idx_audit_logs_actor_id ON audit_logs USING btree (actor_id);

CREATE INDEX idx_audit_logs_created_at ON audit_logs USING btree (created_at DESC);

CREATE INDEX idx_audit_logs_resource ON audit_logs USING btree (resource_type, resource_id);

CREATE INDEX idx_audit_logs_tenant_id ON audit_logs USING btree (tenant_id);

CREATE INDEX idx_comments_task ON task_comments USING btree (task_id, created_at) WHERE (deleted_at IS NULL);

CREATE INDEX idx_device_tokens_user_id ON device_tokens USING btree (user_id);

CREATE INDEX idx_drive_file_revisions_file_id_created_at ON drive_file_revisions USING btree (file_id, created_at);

CREATE INDEX idx_drive_file_sections_body_trgm ON drive_file_sections USING gin (body gin_trgm_ops);

CREATE INDEX idx_drive_files_folder ON drive_files USING btree (folder_id);

CREATE INDEX idx_drive_folder_shares_folder_user ON drive_folder_shares USING btree (folder_id, shared_with_user_id);

CREATE INDEX idx_drive_folders_parent ON drive_folders USING btree (parent_id);

CREATE INDEX idx_forge_branch_links_task ON forge_branch_links USING btree (task_id);

CREATE INDEX idx_forge_commit_links_task ON forge_commit_links USING btree (task_id);

CREATE INDEX idx_forge_integrations_repo ON forge_integrations USING btree (host, host_url, repo_owner, repo_name);

CREATE INDEX idx_forge_integrations_repo_id ON forge_integrations USING btree (host_url, repo_id);

CREATE INDEX idx_forge_pr_commits_commit ON forge_pull_request_commits USING btree (commit_id);

CREATE INDEX idx_forge_pr_links_task ON forge_pull_request_links USING btree (task_id);

CREATE INDEX idx_forge_pr_roles_task ON forge_pull_request_roles USING btree (task_id);

CREATE INDEX idx_forge_webhook_deliveries_created_at ON forge_webhook_deliveries USING btree (created_at);

CREATE INDEX idx_github_issue_links_integration ON github_issue_links USING btree (integration_id);

CREATE INDEX idx_github_issue_links_pending ON github_issue_links USING btree (id) WHERE pending_push;

CREATE INDEX idx_notifications_email_pending ON notifications USING btree (created_at) WHERE ((email_queued_at IS NOT NULL) AND (emailed_at IS NULL));

CREATE INDEX idx_notifications_project ON notifications USING btree (project_id);

CREATE INDEX idx_notifications_user_created_id ON notifications USING btree (user_id, created_at DESC, id DESC);

CREATE INDEX idx_notifications_user_unread ON notifications USING btree (user_id, created_at DESC) WHERE (read_at IS NULL);

CREATE INDEX idx_oauth_connections_user ON oauth_connections USING btree (user_id);

CREATE INDEX idx_oauth_tokens_grant_id ON oauth_tokens USING btree (grant_id);

CREATE INDEX idx_passkeys_user ON passkeys USING btree (user_id);

CREATE INDEX idx_personal_token_tenants_tenant ON personal_token_tenants USING btree (tenant_id);

CREATE INDEX idx_personal_tokens_token_hash ON personal_tokens USING btree (token_hash);

CREATE INDEX idx_project_custom_fields_project_position ON project_custom_fields USING btree (project_id, "position");

CREATE INDEX idx_project_members_user ON project_members USING btree (user_id, project_id);

CREATE INDEX idx_project_task_views_project ON project_task_views USING btree (project_id);

CREATE INDEX idx_project_task_views_project_created_by ON project_task_views USING btree (project_id, created_by);

CREATE INDEX idx_reactions_target ON reactions USING btree (target_type, target_id);

CREATE INDEX idx_reactions_task ON reactions USING btree (task_id);

CREATE INDEX idx_recovery_codes_user ON recovery_codes USING btree (user_id);

CREATE INDEX idx_review_finding_edits_finding ON review_finding_edits USING btree (finding_id, created_at);

CREATE INDEX idx_review_finding_transitions_finding ON review_finding_transitions USING btree (finding_id, created_at);

CREATE INDEX idx_review_findings_carried_from ON review_findings USING btree (carried_from_finding_id);

CREATE INDEX idx_review_findings_review ON review_findings USING btree (review_id);

CREATE INDEX idx_reviews_project_repo_pr ON reviews USING btree (project_id, host, host_url, repo_owner, repo_name, pr_number);

CREATE UNIQUE INDEX idx_sprints_active_per_project ON sprints USING btree (project_id) WHERE ((status)::text = 'active'::text);

CREATE INDEX idx_sprints_project ON sprints USING btree (project_id);

CREATE INDEX idx_task_assignees_user ON task_assignees USING btree (user_id, task_id);

CREATE INDEX idx_task_attachments_task ON task_attachments USING btree (task_id);

CREATE INDEX idx_task_description_revisions_task_id_created_at ON task_description_revisions USING btree (task_id, created_at);

CREATE INDEX idx_task_labels_label_id ON task_labels USING btree (label_id);

CREATE INDEX idx_task_relations_blocked_task_id ON task_relations USING btree (blocked_task_id);

CREATE INDEX idx_tasks_parent ON tasks USING btree (parent_task_id) WHERE (parent_task_id IS NOT NULL);

CREATE INDEX idx_tasks_project ON tasks USING btree (project_id) WHERE (deleted_at IS NULL);

CREATE INDEX idx_tasks_project_created ON tasks USING btree (project_id, created_at DESC, id DESC) WHERE ((deleted_at IS NULL) AND (is_archived = false));

CREATE INDEX idx_tasks_project_updated ON tasks USING btree (project_id, updated_at DESC, id DESC) WHERE ((deleted_at IS NULL) AND (is_archived = false));

CREATE INDEX idx_tasks_search_vector ON tasks USING gin (search_vector);

CREATE INDEX idx_tasks_sprint ON tasks USING btree (sprint_id) WHERE (sprint_id IS NOT NULL);

CREATE INDEX idx_tasks_status ON tasks USING btree (status_id);

CREATE INDEX idx_tasks_task_type_id ON tasks USING btree (task_type_id);

CREATE INDEX idx_tasks_title_trgm ON tasks USING gin (title gin_trgm_ops);

CREATE INDEX idx_tenant_invitations_email ON tenant_invitations USING btree (email, created_at DESC, id DESC);

CREATE INDEX idx_tenant_members_user ON tenant_members USING btree (user_id);

CREATE INDEX idx_tenants_owner ON tenants USING btree (owner_id);

CREATE INDEX idx_time_logs_task ON time_logs USING btree (task_id);

CREATE INDEX idx_time_logs_user_date ON time_logs USING btree (user_id, logged_at);

CREATE INDEX idx_webhook_deliveries_created ON webhook_deliveries USING btree (created_at);

CREATE INDEX idx_webhook_deliveries_pending ON webhook_deliveries USING btree (next_attempt_at) WHERE (next_attempt_at IS NOT NULL);

CREATE INDEX idx_webhook_deliveries_webhook ON webhook_deliveries USING btree (webhook_id, created_at DESC);

CREATE INDEX idx_webhooks_project ON webhooks USING btree (project_id);

CREATE UNIQUE INDEX labels_project_name_unique ON labels USING btree (project_id, name);

CREATE UNIQUE INDEX projects_key_tenant_unique ON projects USING btree (tenant_id, key);

CREATE UNIQUE INDEX uq_task_assignees_task_user ON task_assignees USING btree (task_id, user_id);

ALTER TABLE ONLY audit_logs
    ADD CONSTRAINT audit_logs_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY audit_logs
    ADD CONSTRAINT audit_logs_tenant_id_fkey FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE SET NULL;

ALTER TABLE ONLY device_tokens
    ADD CONSTRAINT device_tokens_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY drive_file_collab
    ADD CONSTRAINT drive_file_collab_file_id_fkey FOREIGN KEY (file_id) REFERENCES drive_files(id) ON DELETE CASCADE;

ALTER TABLE ONLY drive_file_collab
    ADD CONSTRAINT drive_file_collab_revision_id_fkey FOREIGN KEY (revision_id) REFERENCES drive_file_revisions(id) ON DELETE SET NULL;

ALTER TABLE ONLY drive_file_collab_updates
    ADD CONSTRAINT drive_file_collab_updates_file_id_fkey FOREIGN KEY (file_id) REFERENCES drive_file_collab(file_id) ON DELETE CASCADE;

ALTER TABLE ONLY drive_file_revisions
    ADD CONSTRAINT drive_file_revisions_file_id_fkey FOREIGN KEY (file_id) REFERENCES drive_files(id) ON DELETE CASCADE;

ALTER TABLE ONLY drive_file_sections
    ADD CONSTRAINT drive_file_sections_drive_file_id_fkey FOREIGN KEY (drive_file_id) REFERENCES drive_files(id) ON DELETE CASCADE;

ALTER TABLE ONLY drive_files
    ADD CONSTRAINT drive_files_folder_id_fkey FOREIGN KEY (folder_id) REFERENCES drive_folders(id) ON DELETE SET NULL;

ALTER TABLE ONLY drive_files
    ADD CONSTRAINT drive_files_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY drive_files
    ADD CONSTRAINT drive_files_tenant_id_fkey FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE;

ALTER TABLE ONLY drive_files
    ADD CONSTRAINT drive_files_uploader_id_fkey FOREIGN KEY (uploader_id) REFERENCES users(id);

ALTER TABLE ONLY drive_folder_shares
    ADD CONSTRAINT drive_folder_shares_created_by_fkey FOREIGN KEY (created_by) REFERENCES users(id);

ALTER TABLE ONLY drive_folder_shares
    ADD CONSTRAINT drive_folder_shares_folder_id_fkey FOREIGN KEY (folder_id) REFERENCES drive_folders(id) ON DELETE CASCADE;

ALTER TABLE ONLY drive_folder_shares
    ADD CONSTRAINT drive_folder_shares_shared_with_user_id_fkey FOREIGN KEY (shared_with_user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY drive_folders
    ADD CONSTRAINT drive_folders_created_by_fkey FOREIGN KEY (created_by) REFERENCES users(id);

ALTER TABLE ONLY drive_folders
    ADD CONSTRAINT drive_folders_parent_id_fkey FOREIGN KEY (parent_id) REFERENCES drive_folders(id) ON DELETE SET NULL;

ALTER TABLE ONLY drive_folders
    ADD CONSTRAINT drive_folders_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY drive_folders
    ADD CONSTRAINT drive_folders_tenant_id_fkey FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_branch_links
    ADD CONSTRAINT forge_branch_links_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_branch_links
    ADD CONSTRAINT forge_branch_links_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_commit_links
    ADD CONSTRAINT forge_commit_links_commit_id_fkey FOREIGN KEY (commit_id) REFERENCES forge_commits(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_commit_links
    ADD CONSTRAINT forge_commit_links_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_commits
    ADD CONSTRAINT forge_commits_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_integrations
    ADD CONSTRAINT forge_integrations_created_by_fkey FOREIGN KEY (created_by) REFERENCES users(id);

ALTER TABLE ONLY forge_integrations
    ADD CONSTRAINT forge_integrations_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_pull_request_commits
    ADD CONSTRAINT forge_pull_request_commits_commit_id_fkey FOREIGN KEY (commit_id) REFERENCES forge_commits(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_pull_request_commits
    ADD CONSTRAINT forge_pull_request_commits_pull_request_id_fkey FOREIGN KEY (pull_request_id) REFERENCES forge_pull_requests(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_pull_request_links
    ADD CONSTRAINT forge_pull_request_links_pull_request_id_fkey FOREIGN KEY (pull_request_id) REFERENCES forge_pull_requests(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_pull_request_links
    ADD CONSTRAINT forge_pull_request_links_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_pull_request_roles
    ADD CONSTRAINT forge_pull_request_roles_pull_request_id_fkey FOREIGN KEY (pull_request_id) REFERENCES forge_pull_requests(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_pull_request_roles
    ADD CONSTRAINT forge_pull_request_roles_set_by_fkey FOREIGN KEY (set_by) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY forge_pull_request_roles
    ADD CONSTRAINT forge_pull_request_roles_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY forge_pull_requests
    ADD CONSTRAINT forge_pull_requests_merge_effects_acknowledged_by_fkey FOREIGN KEY (merge_effects_acknowledged_by) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY forge_pull_requests
    ADD CONSTRAINT forge_pull_requests_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY github_issue_links
    ADD CONSTRAINT github_issue_links_integration_id_fkey FOREIGN KEY (integration_id) REFERENCES forge_integrations(id) ON DELETE CASCADE;

ALTER TABLE ONLY github_issue_links
    ADD CONSTRAINT github_issue_links_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY github_issue_links
    ADD CONSTRAINT github_issue_links_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY labels
    ADD CONSTRAINT labels_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY milestones
    ADD CONSTRAINT milestones_created_by_fkey FOREIGN KEY (created_by) REFERENCES users(id);

ALTER TABLE ONLY milestones
    ADD CONSTRAINT milestones_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY notification_settings
    ADD CONSTRAINT notification_settings_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY notification_settings
    ADD CONSTRAINT notification_settings_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY notifications
    ADD CONSTRAINT notifications_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY notifications
    ADD CONSTRAINT notifications_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY notifications
    ADD CONSTRAINT notifications_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY oauth_connections
    ADD CONSTRAINT oauth_connections_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY oauth_tokens
    ADD CONSTRAINT oauth_tokens_grant_id_fkey FOREIGN KEY (grant_id) REFERENCES personal_tokens(id) ON DELETE CASCADE;

ALTER TABLE ONLY passkeys
    ADD CONSTRAINT passkeys_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY personal_token_tenants
    ADD CONSTRAINT personal_token_tenants_tenant_id_fkey FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE;

ALTER TABLE ONLY personal_token_tenants
    ADD CONSTRAINT personal_token_tenants_token_id_fkey FOREIGN KEY (token_id) REFERENCES personal_tokens(id) ON DELETE CASCADE;

ALTER TABLE ONLY personal_tokens
    ADD CONSTRAINT personal_tokens_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY project_custom_fields
    ADD CONSTRAINT project_custom_fields_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY project_members
    ADD CONSTRAINT project_members_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY project_members
    ADD CONSTRAINT project_members_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY project_statuses
    ADD CONSTRAINT project_statuses_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY project_task_counters
    ADD CONSTRAINT project_task_counters_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY project_task_types
    ADD CONSTRAINT project_task_types_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY project_task_views
    ADD CONSTRAINT project_task_views_created_by_fkey FOREIGN KEY (created_by) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY project_task_views
    ADD CONSTRAINT project_task_views_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY projects
    ADD CONSTRAINT projects_personal_owner_id_fkey FOREIGN KEY (personal_owner_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY projects
    ADD CONSTRAINT projects_tenant_id_fkey FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE;

ALTER TABLE ONLY reactions
    ADD CONSTRAINT reactions_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY reactions
    ADD CONSTRAINT reactions_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY recovery_codes
    ADD CONSTRAINT recovery_codes_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY review_finding_edits
    ADD CONSTRAINT review_finding_edits_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES users(id);

ALTER TABLE ONLY review_finding_edits
    ADD CONSTRAINT review_finding_edits_finding_id_fkey FOREIGN KEY (finding_id) REFERENCES review_findings(id) ON DELETE CASCADE;

ALTER TABLE ONLY review_finding_transitions
    ADD CONSTRAINT review_finding_transitions_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES users(id);

ALTER TABLE ONLY review_finding_transitions
    ADD CONSTRAINT review_finding_transitions_finding_id_fkey FOREIGN KEY (finding_id) REFERENCES review_findings(id) ON DELETE CASCADE;

ALTER TABLE ONLY review_findings
    ADD CONSTRAINT review_findings_carried_from_finding_id_fkey FOREIGN KEY (carried_from_finding_id) REFERENCES review_findings(id) ON DELETE SET NULL;

ALTER TABLE ONLY review_findings
    ADD CONSTRAINT review_findings_deferred_task_id_fkey FOREIGN KEY (deferred_task_id) REFERENCES tasks(id) ON DELETE SET NULL;

ALTER TABLE ONLY review_findings
    ADD CONSTRAINT review_findings_fixed_by_fkey FOREIGN KEY (fixed_by) REFERENCES users(id);

ALTER TABLE ONLY review_findings
    ADD CONSTRAINT review_findings_review_id_fkey FOREIGN KEY (review_id) REFERENCES reviews(id) ON DELETE CASCADE;

ALTER TABLE ONLY reviews
    ADD CONSTRAINT reviews_carried_by_fkey FOREIGN KEY (carried_by) REFERENCES users(id);

ALTER TABLE ONLY reviews
    ADD CONSTRAINT reviews_carried_from_review_id_fkey FOREIGN KEY (carried_from_review_id) REFERENCES reviews(id) ON DELETE SET NULL;

ALTER TABLE ONLY reviews
    ADD CONSTRAINT reviews_integration_id_fkey FOREIGN KEY (integration_id) REFERENCES forge_integrations(id) ON DELETE SET NULL;

ALTER TABLE ONLY reviews
    ADD CONSTRAINT reviews_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY reviews
    ADD CONSTRAINT reviews_reviewer_id_fkey FOREIGN KEY (reviewer_id) REFERENCES users(id);

ALTER TABLE ONLY sprints
    ADD CONSTRAINT sprints_created_by_fkey FOREIGN KEY (created_by) REFERENCES users(id);

ALTER TABLE ONLY sprints
    ADD CONSTRAINT sprints_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_activities
    ADD CONSTRAINT task_activities_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_activities
    ADD CONSTRAINT task_activities_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY task_assignees
    ADD CONSTRAINT task_assignees_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_assignees
    ADD CONSTRAINT task_assignees_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_attachments
    ADD CONSTRAINT task_attachments_created_by_fkey FOREIGN KEY (created_by) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_attachments
    ADD CONSTRAINT task_attachments_drive_file_id_fkey FOREIGN KEY (drive_file_id) REFERENCES drive_files(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_attachments
    ADD CONSTRAINT task_attachments_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_comments
    ADD CONSTRAINT task_comments_parent_comment_id_fkey FOREIGN KEY (parent_comment_id) REFERENCES task_comments(id) ON DELETE SET NULL;

ALTER TABLE ONLY task_comments
    ADD CONSTRAINT task_comments_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_comments
    ADD CONSTRAINT task_comments_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_custom_field_values
    ADD CONSTRAINT task_custom_field_values_field_id_fkey FOREIGN KEY (field_id) REFERENCES project_custom_fields(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_custom_field_values
    ADD CONSTRAINT task_custom_field_values_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_description_revisions
    ADD CONSTRAINT task_description_revisions_editor_id_fkey FOREIGN KEY (editor_id) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY task_description_revisions
    ADD CONSTRAINT task_description_revisions_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_labels
    ADD CONSTRAINT task_labels_label_id_fkey FOREIGN KEY (label_id) REFERENCES labels(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_labels
    ADD CONSTRAINT task_labels_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_relations
    ADD CONSTRAINT task_relations_blocked_task_id_fkey FOREIGN KEY (blocked_task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_relations
    ADD CONSTRAINT task_relations_blocker_task_id_fkey FOREIGN KEY (blocker_task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_timers
    ADD CONSTRAINT task_timers_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_timers
    ADD CONSTRAINT task_timers_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_watchers
    ADD CONSTRAINT task_watchers_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY task_watchers
    ADD CONSTRAINT task_watchers_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_created_by_fkey FOREIGN KEY (created_by) REFERENCES users(id);

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_milestone_id_fkey FOREIGN KEY (milestone_id) REFERENCES milestones(id) ON DELETE SET NULL;

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_parent_task_id_fkey FOREIGN KEY (parent_task_id) REFERENCES tasks(id) ON DELETE SET NULL;

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_sprint_id_fkey FOREIGN KEY (sprint_id) REFERENCES sprints(id) ON DELETE SET NULL;

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_status_id_fkey FOREIGN KEY (status_id) REFERENCES project_statuses(id);

ALTER TABLE ONLY tasks
    ADD CONSTRAINT tasks_task_type_id_fkey FOREIGN KEY (task_type_id) REFERENCES project_task_types(id) ON DELETE SET NULL;

ALTER TABLE ONLY tenant_invitations
    ADD CONSTRAINT tenant_invitations_invited_by_fkey FOREIGN KEY (invited_by) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY tenant_invitations
    ADD CONSTRAINT tenant_invitations_tenant_id_fkey FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE;

ALTER TABLE ONLY tenant_members
    ADD CONSTRAINT tenant_members_tenant_id_fkey FOREIGN KEY (tenant_id) REFERENCES tenants(id) ON DELETE CASCADE;

ALTER TABLE ONLY tenant_members
    ADD CONSTRAINT tenant_members_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY tenants
    ADD CONSTRAINT tenants_owner_id_fkey FOREIGN KEY (owner_id) REFERENCES users(id);

ALTER TABLE ONLY time_logs
    ADD CONSTRAINT time_logs_task_id_fkey FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE;

ALTER TABLE ONLY time_logs
    ADD CONSTRAINT time_logs_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY totp_credentials
    ADD CONSTRAINT totp_credentials_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY users
    ADD CONSTRAINT users_bot_tenant_id_fkey FOREIGN KEY (bot_tenant_id) REFERENCES tenants(id) ON DELETE CASCADE;

ALTER TABLE ONLY webhook_deliveries
    ADD CONSTRAINT webhook_deliveries_webhook_id_fkey FOREIGN KEY (webhook_id) REFERENCES webhooks(id) ON DELETE CASCADE;

ALTER TABLE ONLY webhooks
    ADD CONSTRAINT webhooks_created_by_fkey FOREIGN KEY (created_by) REFERENCES users(id);

ALTER TABLE ONLY webhooks
    ADD CONSTRAINT webhooks_project_id_fkey FOREIGN KEY (project_id) REFERENCES projects(id) ON DELETE CASCADE;

INSERT INTO system_settings DEFAULT VALUES ON CONFLICT DO NOTHING;
