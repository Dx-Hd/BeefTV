-- Auto-generated from real Go backend database.MigrateLocalSchema (v59)
CREATE TABLE `agent_lessons` (`id` text,`topic` text,`category` text,`situation` text,`lesson` text,`source` text,`steps_json` text,`status` text,`author_user_id` text,`hits` integer,`injected` integer,`last_verified_at` datetime,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `agent_memory_settings` (`user_id` text,`compact_interval` text,`logical_model_id` text,`channel_id` text,`channel_model_key` text,`model` text,`last_compact_at` datetime,`compact_started_at` datetime,`compact_task_id` text,`last_status` text,`last_summary_json` text,`last_error` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`user_id`));

CREATE TABLE `agent_op_records` (`user_id` text,`op_id` text,`op` text,`payload_hash` text,`status` text,`result_json` text,`turn_id` text,`caller_kind` text,`client_id` text,`client_label` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`user_id`,`op_id`));

CREATE TABLE `agent_profiles` (`id` text,`user_id` text,`scope` text,`project_id` text,`canvas_id` text,`content` text,`revision` integer,`hash` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `api_call_logs` (`id` text,`user_id` text,`trace_id` text,`request_id` text,`channel_id` text,`task_id` text,`source` text,`capability` text,`operation` text,`request_kind` text,`api_format` text,`method` text,`path` text,`model` text,`status` text,`status_code` integer,`duration_ms` integer,`poll_count` integer,`provider_status` text,`input_tokens` integer,`output_tokens` integer,`cached_tokens` integer,`usage_available` numeric,`media_count` integer,`video_seconds` integer,`provider_request_id` text,`estimated_cost_micros` integer,`cost_available` numeric,`currency` text,`error_code` text,`error` text,`concurrency_limit` integer,`upstream_url` text,`request_content_type` text,`request_body` text,`response_body` text,`started_at` datetime,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `ark_private_asset_bindings` (`id` text,`user_id` text,`resource_id` text,`project_name` text,`asset_group_id` text,`ark_asset_id` text,`status` text,`error` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `asset_folders` (`id` text,`user_id` text,`name` text,`name_key` text,`position` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `asset_representations` (`id` text,`task_id` text,`asset_version_id` text,`resource_id` text,`media_type` text,`role` text,`metadata_json` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `asset_versions` (`id` text,`asset_id` text,`version` integer,`status` text,`definition_json` text,`prompt` text,`note` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `assets` (`id` text,`user_id` text,`folder_id` text,`kind` text,`category` text,`status` text,`primary_version_id` text,`title` text,`payload_json` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `assistant_continuations` (`id` text,`user_id` text,`canvas_id` text,`session_id` text,`scope_id` text,`scope_revision` integer,`source_turn_id` text,`proposal_id` text,`kind` text,`permission_mode` text,`source_node_ids` text,`manifest_json` text,`task_ids_json` text,`request_id` text,`turn_id` text,`state` text,`revision` integer,`revision_before` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `assistant_skill_context_mutations` (`user_id` text,`canvas_id` text,`durable_session_id` text,`request_id` text,`digest` text NOT NULL,`result_json` text NOT NULL,`created_at` datetime,PRIMARY KEY (`user_id`,`canvas_id`,`durable_session_id`,`request_id`));

CREATE TABLE `assistant_skill_contexts` (`user_id` text,`canvas_id` text,`durable_session_id` text,`scope_id` text NOT NULL,`revision` integer NOT NULL,`active_pins_json` text NOT NULL,`lifecycle` text NOT NULL,`updated_at` datetime,PRIMARY KEY (`user_id`,`canvas_id`,`durable_session_id`));

CREATE TABLE `assistant_turns` (`continuation_invalidated` numeric NOT NULL DEFAULT false,`generation_authorization_json` text,`durable_native_sources` text,`durable_session_id` text,`turn_id` text,`user_id` text NOT NULL,`canvas_id` text NOT NULL,`permission_mode` text,`canvas_snapshots_json` text,`revision_before` integer,`created_at` datetime,`updated_at` datetime,`state` text NOT NULL,`selected_node_ids` text,`referenced_asset_ids` text,`referenced_canvas_ids` text,`associated_asset_ids` text,`associated_task_ids` text,`skill_pins_json` text,`undone` numeric,`change_json` text,`document` text,PRIMARY KEY (`turn_id`));

CREATE TABLE `canvas_drawings` (`user_id` text,`canvas_id` text,`drawing_id` text,`engine` text NOT NULL,`revision` integer NOT NULL DEFAULT 1,`snapshot_json` text,`shape_count` integer,`page_count` integer,`preview_resource_id` text,`render_resource_id` text,`render_page_id` text,`render_width` integer,`render_height` integer,`render_mime_type` text,`render_background` text,`render_storage_key` text,`deleted_at` datetime,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`user_id`,`canvas_id`,`drawing_id`));

CREATE TABLE `canvas_library_folders` (`id` text,`user_id` text,`name` text,`cover_resource_id` text,`deleted_at` datetime,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `canvas_projects` (`id` text,`user_id` text,`project_id` text,`library_folder_id` text,`title` text,`payload_json` text,`revision` integer NOT NULL DEFAULT 1,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `canvas_snapshot_resources` (`snapshot_id` text,`resource_id` text,PRIMARY KEY (`snapshot_id`,`resource_id`),CONSTRAINT `fk_canvas_snapshot_resources_resource` FOREIGN KEY (`resource_id`) REFERENCES `resources`(`id`) ON DELETE RESTRICT);

CREATE TABLE `canvas_snapshots` (`id` text,`canvas_id` text NOT NULL,`user_id` text NOT NULL,`revision` integer NOT NULL,`title` text,`node_count` integer,`connection_count` integer,`payload_bytes` integer,`payload_json` text NOT NULL,`reason` text,`content_updated_at` datetime,`created_at` datetime NOT NULL,PRIMARY KEY (`id`));

CREATE TABLE `canvas_unit_links` (`id` text,`project_id` text,`canvas_id` text,`unit_id` text,`role` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `canvas_workflow_resources` (`owner_id` text,`resource_id` text,`user_id` text,PRIMARY KEY (`owner_id`,`resource_id`));

CREATE TABLE `canvas_workflow_revisions` (`template_id` text,`revision` integer,`user_id` text,`name` text,`description` text,`definition_json` text,`recipe_cipher` text,PRIMARY KEY (`template_id`,`revision`));

CREATE TABLE `canvas_workflow_runs` (`template_revision` integer NOT NULL DEFAULT 1,`id` text,`user_id` text,`client_operation_id` text,`request_hash` text,`template_id` text,`template_name` text,`definition_json` text,`recipe_cipher` text,`state_json` text,`status` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `canvas_workflows` (`revision` integer NOT NULL DEFAULT 1,`id` text,`user_id` text,`name` text,`description` text,`definition_json` text,`recipe_cipher` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `channel_model_variants` (`id` text,`channel_model_id` text,`selector_key` text NOT NULL DEFAULT "{}",`selector_json` text NOT NULL DEFAULT "{}",`resolution` text NOT NULL DEFAULT "*",`video_seconds` integer NOT NULL DEFAULT 0,`provider_model_key` text,`enabled` numeric,`created_at` datetime,`updated_at` datetime,`deleted_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `channel_models` (`id` text,`channel_id` text,`model_key` text,`provider_model_key` text,`display_name` text,`sort_order` integer NOT NULL DEFAULT 0,`icon` text,`capability` text,`protocol` text,`enabled` numeric,`capability_config_json` text,`capability_version` integer,`created_at` datetime,`updated_at` datetime,`deleted_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `character_voice_bindings` (`id` text,`asset_version_id` text,`voice_profile_id` text,`instructions` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `cloud_agent_canvas_mutations` (`id` text,`run_id` text,`user_id` text,`canvas_id` text,`step_id` text,`operation` text,`before_snapshot_hash` text,`after_snapshot_hash` text,`before_json` text,`has_submitted_task` numeric,`status` text,`created_at` datetime,`undone_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `cloud_agent_executions` (`id` text,`user_id` text,`status` text,`revision` integer,`canvas_id` text,`active_task_id` text,`media_task_id` text,`cleanup_pending` numeric NOT NULL DEFAULT false,`failure_message` text,`state_json` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `creation_conversations` (`user_id` text NOT NULL,`conversation_id` text NOT NULL,`revision` integer NOT NULL,`document` text NOT NULL,`deleted` numeric NOT NULL DEFAULT false,`import_operation_id` text,`import_hash` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`user_id`,`conversation_id`));

CREATE TABLE `creation_runs` (`id` text,`user_id` text,`client_key` text,`create_hash` text,`canvas_id` text,`revision` integer,`execution_epoch` integer,`execution_owner` text,`lease_expires_at` datetime,`status` text,`state_json` text,`approved_proposal_version` integer,`approved_proposal_hash` text,`approved_operations_json` text,`approved_canvas_json` text,`approved_at` datetime,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `creation_submissions` (`id` text,`user_id` text,`run_id` text,`item_key` text,`proposal_version` integer,`proposal_hash` text,`request_json` text,`request_hash` text,`execution_json` text,`config_signature` text,`approved_at` datetime,`revoked_at` datetime,`task_id` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_art_critique_runs` (`id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`client_run_id` text NOT NULL,`canvas_id` text NOT NULL,`canvas_revision` integer NOT NULL,`node_id` text NOT NULL,`source_node_id` text NOT NULL,`resource_id` text NOT NULL,`content_sha256` text NOT NULL,`model_key` text NOT NULL,`config_revision` integer NOT NULL,`status` text NOT NULL,`delivery_sha256` text NOT NULL DEFAULT "",`delivered_revision` integer NOT NULL DEFAULT 0,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_art_critique_stages` (`id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`run_id` text NOT NULL,`name` text NOT NULL,`operation_id` text NOT NULL,`request_json` text NOT NULL,`request_hash` text NOT NULL,`request_sha256` text NOT NULL,`target_sha256` text NOT NULL,`headers_sha256` text NOT NULL,`confirmation` text NOT NULL,`rate_revision` integer NOT NULL,`points` integer NOT NULL,`charge_id` text NOT NULL,`charge_fingerprint` text NOT NULL,`task_id` text NOT NULL,`state` text NOT NULL,`send_token` text NOT NULL DEFAULT "",`response_json` text NOT NULL DEFAULT "",`response_sha256` text NOT NULL DEFAULT "",`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_assistant_model_calls` (`turn_id` text,`call_id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`canvas_id` text NOT NULL,`session_hash` text NOT NULL,`task_id` text NOT NULL,`charge_id` text NOT NULL,`state` text NOT NULL,`send_token` text NOT NULL DEFAULT "",`response_type` text,`response_hash` text,`response_body` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`turn_id`,`call_id`));

CREATE TABLE `dxtv_team_assistant_model_proposals` (`turn_id` text,`call_id` text,`model_key` text NOT NULL,`prompt_hash` text NOT NULL,`input_fingerprint` text NOT NULL,`request_fingerprint` text NOT NULL,`target_fingerprint` text NOT NULL,`header_fingerprint` text NOT NULL,`canvas_revision` integer NOT NULL,`config_revision` integer NOT NULL,`rate_revision` integer NOT NULL,`points` integer NOT NULL,`max_output_tokens` integer NOT NULL,`state` text NOT NULL,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`turn_id`,`call_id`));

CREATE TABLE `dxtv_team_assistant_operations` (`turn_id` text,`operation_id` text,`operation` text NOT NULL,`payload_hash` text NOT NULL,`expected_revision` integer NOT NULL,`created_at` datetime,PRIMARY KEY (`turn_id`,`operation_id`));

CREATE TABLE `dxtv_team_assistant_receipts` (`turn_id` text,`operation_id` text,`operation` text NOT NULL,`payload_hash` text NOT NULL,`expected_revision` integer NOT NULL,`result_json` text NOT NULL,`created_at` datetime,PRIMARY KEY (`turn_id`,`operation_id`));

CREATE TABLE `dxtv_team_assistant_turns` (`id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`canvas_id` text NOT NULL,`permission` text NOT NULL,`state` text NOT NULL,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_canvas_workflow_revisions` (`template_id` text,`revision` integer,`team_id` text NOT NULL,`name` text,`description` text,`definition_json` text,PRIMARY KEY (`template_id`,`revision`));

CREATE TABLE `dxtv_team_canvas_workflow_run_steps` (`id` text,`team_id` text NOT NULL,`run_id` text NOT NULL,`sequence` integer NOT NULL,`node_id` text NOT NULL,`node_title` text NOT NULL,`node_json` text NOT NULL,`canvas_node_id` text NOT NULL,`previous_canvas_node_id` text,`step_operation_id` text NOT NULL,`status` text NOT NULL,`canvas_revision` integer NOT NULL,`delivery_canvas_revision` integer NOT NULL,`confirmed_points` integer NOT NULL,`config_revision` integer NOT NULL,`rate_revision` integer NOT NULL,`charge_id` text,`task_id` text,`resource_id` text,`resource_fingerprint` text,`reference_resource_id` text,`reference_fingerprint` text,`error` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_canvas_workflow_runs` (`id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`client_operation_id` text NOT NULL,`request_hash` text NOT NULL,`canvas_id` text NOT NULL,`instance_id` text NOT NULL,`template_id` text NOT NULL,`template_revision` integer NOT NULL,`template_name` text NOT NULL,`source_canvas_revision` integer NOT NULL,`canvas_revision` integer NOT NULL,`node_id` text NOT NULL,`node_title` text NOT NULL,`canvas_node_id` text NOT NULL,`step_operation_id` text NOT NULL,`status` text NOT NULL,`confirmed_points` integer NOT NULL,`config_revision` integer NOT NULL,`rate_revision` integer NOT NULL,`charge_id` text,`task_id` text,`resource_id` text,`error` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_canvas_workflows` (`id` text,`team_id` text NOT NULL,`creator_member_id` text NOT NULL,`revision` integer NOT NULL,`name` text,`description` text,`definition_json` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_generation_batches` (`id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`operation_id` text NOT NULL,`request_hash` text NOT NULL,`canvas_id` text NOT NULL,`points` integer NOT NULL,`charge_ids` text NOT NULL,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_generation_charges` (`id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`operation_id` text NOT NULL,`request_hash` text NOT NULL,`canvas_id` text NOT NULL,`node_id` text NOT NULL,`task_id` text NOT NULL,`route_run` integer NOT NULL,`status` text NOT NULL,`kind` text NOT NULL DEFAULT "video",`model_key` text NOT NULL,`resolution` text NOT NULL,`aspect_ratio` text NOT NULL DEFAULT "",`generate_audio` numeric NOT NULL DEFAULT false,`has_mask` numeric NOT NULL DEFAULT false,`transparent_background` numeric NOT NULL DEFAULT false,`quality` text NOT NULL DEFAULT "",`image_reference_key` text NOT NULL DEFAULT "",`media_reference_snapshot` text NOT NULL DEFAULT "",`media_skill_proof_hash` text NOT NULL DEFAULT "",`media_character_proof_hash` text NOT NULL DEFAULT "",`audio_voice` text NOT NULL DEFAULT "",`audio_format` text NOT NULL DEFAULT "",`audio_speed` text NOT NULL DEFAULT "",`audio_pitch` text NOT NULL DEFAULT "",`audio_volume` text NOT NULL DEFAULT "",`text_characters` integer NOT NULL DEFAULT 0,`points_per_thousand` integer NOT NULL DEFAULT 0,`api_cost_micros_per_thousand` integer NOT NULL DEFAULT 0,`duration_ms` integer NOT NULL,`points` integer NOT NULL,`points_per_second` integer NOT NULL,`api_cost_micros` integer NOT NULL,`api_cost_micros_per_sec` integer NOT NULL,`rate_revision` integer NOT NULL,`config_revision` integer NOT NULL,`canvas_revision` integer NOT NULL,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_group_members` (`group_id` text,`member_id` text,PRIMARY KEY (`group_id`,`member_id`));

CREATE TABLE `dxtv_team_groups` (`id` text,`team_id` text NOT NULL,`name` text NOT NULL,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_invitations` (`id` text,`team_id` text NOT NULL,`secret_hash` text NOT NULL,`role` text NOT NULL,`expires_at` datetime NOT NULL,`used_at` datetime,`revoked_at` datetime,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_member_point_limits` (`member_id` text,`team_id` text NOT NULL,`point_limit` integer,`revision` integer NOT NULL,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`member_id`));

CREATE TABLE `dxtv_team_members` (`id` text,`team_id` text NOT NULL,`user_id` text,`login` text NOT NULL,`display_name` text NOT NULL,`password_hash` text NOT NULL,`role` text NOT NULL,`active` numeric NOT NULL,`login_failures` integer NOT NULL DEFAULT 0,`locked_until` datetime,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_point_accounts` (`team_id` text,`balance` integer NOT NULL,`updated_at` datetime,PRIMARY KEY (`team_id`));

CREATE TABLE `dxtv_team_point_events` (`member_id` text DEFAULT "",`charge_id` text DEFAULT "",`source_event_id` text DEFAULT "",`corrected_total` integer,`id` text,`team_id` text NOT NULL,`operation_id` text NOT NULL,`actor_id` text NOT NULL,`kind` text NOT NULL,`amount` integer NOT NULL,`note` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_team_sessions` (`secret_hash` text,`member_id` text NOT NULL,`expires_at` datetime NOT NULL,`created_at` datetime,PRIMARY KEY (`secret_hash`));

CREATE TABLE `dxtv_team_text_submissions` (`task_id` text,`team_id` text NOT NULL,`charge_id` text NOT NULL,`route_run` integer NOT NULL,`charge_fingerprint` text NOT NULL,`input_fingerprint` text NOT NULL,`request_fingerprint` text NOT NULL,`target_fingerprint` text NOT NULL,`header_fingerprint` text NOT NULL,`max_output_tokens` integer NOT NULL,`state` text NOT NULL,`send_token` text NOT NULL DEFAULT "",`result_json` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`task_id`));

CREATE TABLE `dxtv_team_upscale_submissions` (`task_id` text,`charge_id` text NOT NULL,`team_id` text NOT NULL,`member_id` text NOT NULL,`canvas_id` text NOT NULL,`processor_node_id` text NOT NULL,`source_node_id` text NOT NULL,`output_node_id` text NOT NULL,`resource_id` text NOT NULL,`source_sha256` text NOT NULL,`source_mime` text NOT NULL,`source_size` integer NOT NULL,`source_width` integer NOT NULL,`source_height` integer NOT NULL,`source_duration_ms` integer NOT NULL,`media_type` text NOT NULL,`mode` text NOT NULL,`model` text NOT NULL,`model_id` text NOT NULL,`scale` integer NOT NULL,`output_format` text NOT NULL,`canvas_revision` integer NOT NULL,`rate_revision` integer NOT NULL,`points` integer NOT NULL,`request_hash` text NOT NULL,`charge_fingerprint` text NOT NULL,`route_run` integer NOT NULL,`created_at` datetime NOT NULL,PRIMARY KEY (`task_id`));

CREATE TABLE `dxtv_team_user_sessions` (`secret_hash` text,`user_id` text NOT NULL,`expires_at` datetime NOT NULL,`created_at` datetime,PRIMARY KEY (`secret_hash`));

CREATE TABLE `dxtv_team_users` (`id` text,`login` text NOT NULL,`display_name` text NOT NULL,`password_hash` text NOT NULL,`active` numeric NOT NULL,`login_failures` integer NOT NULL DEFAULT 0,`locked_until` datetime,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `dxtv_teams` (`id` text,`workspace_id` text NOT NULL,`name` text NOT NULL,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `id_sequences` (`name` text,`value` integer,`updated_at` datetime,PRIMARY KEY (`name`));

CREATE TABLE `image_submissions` (`attempt_id` text,`task_id` text,`user_id` text,`request_cipher` text,`query_cipher` text,`send_count` integer,`response_accepted` numeric,`team_send_token` text NOT NULL DEFAULT "",`team_send_expires_at` datetime,`team_send_state` text NOT NULL DEFAULT "",`created_at` datetime,PRIMARY KEY (`attempt_id`));

CREATE TABLE `local_schema_migrations` (`version` integer,`name` text,`applied_at` datetime,PRIMARY KEY (`version`));

CREATE TABLE `logical_model_revisions` (`id` text,`logical_model_id` text,`version` integer,`capability_spec_json` text,`default_options_json` text,`created_by` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `logical_model_routes` (`id` text,`logical_model_revision_id` text,`channel_model_id` text,`enabled` numeric,`priority` integer,`weight` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `logical_models` (`id` text,`code` text,`name` text,`icon` text,`description` text,`capability` text,`enabled` numeric,`sort_order` integer,`revision_sequence` integer NOT NULL DEFAULT 0,`active_revision_id` text,`source_channel_model_id` text,`legacy_model_ids_json` text,`archived_at` datetime,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `model_channels` (`id` text,`user_id` text,`scope` text,`enabled` numeric,`name` text,`public_alias` text NOT NULL DEFAULT "",`sort_order` integer NOT NULL DEFAULT 0,`base_url` text,`api_key` text,`secret_key` text,`api_format` text,`concurrency_limit` integer,`models_json` text,`retired_models_json` text,`headers_json` text,`created_at` datetime,`updated_at` datetime,`deleted_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `plugin_platform_states` (`plugin_id` text,`available` numeric,`updated_by` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`plugin_id`));

CREATE TABLE `production_task_links` (`id` text,`task_id` text,`project_id` text,`canvas_id` text,`unit_id` text,`shot_id` text,`workflow_step_id` text,`artifact_type` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `project_asset_candidates` (`id` text,`project_id` text,`unit_id` text,`shot_id` text,`name` text,`name_key` text,`category` text,`status` text,`source` text,`details_json` text,`resolved_asset_id` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `project_asset_folders` (`id` text,`project_id` text,`parent_id` text,`name` text,`name_key` text,`style` text,`theme` text,`position` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `project_asset_links` (`id` text,`project_id` text,`asset_id` text,`folder_id` text,`position` integer,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `project_folders` (`id` text,`user_id` text,`parent_id` text,`name` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `project_units` (`id` text,`project_id` text,`parent_id` text,`kind` text,`title` text,`source_text` text,`word_count` integer,`status` text,`position` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `projects` (`id` text,`user_id` text,`name` text,`type` text,`aspect_ratio` text,`source_type` text,`description` text,`folder_id` text,`cover_resource_id` text,`style_preset_id` text,`style_profile_json` text,`default_image_model` text,`default_video_model` text,`status` text,`revision` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `prompt_templates` (`id` text,`operation` text,`name` text,`version` integer,`content` text,`output_type` text,`enabled` numeric,`created_by` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `resource_deletion_jobs` (`id` text,`user_id` text,`resource_id` text,`provider` text,`endpoint` text,`bucket` text,`storage_setting_id` text,`object_key` text,`status` text,`attempts` integer,`last_error` text,`next_attempt_at` datetime,`lease_owner` text,`lease_expires_at` datetime,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `resources` (`id` text,`user_id` text,`kind` text,`status` text,`provider` text,`endpoint` text,`bucket` text,`storage_setting_id` text,`object_key` text,`public_url` text,`mime_type` text,`size` integer,`width` integer,`height` integer,`duration_ms` integer,`e_tag` text,`playback_status` text,`playback_object_key` text,`playback_error` text,`upload_key` text,`error` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `results` (`id` text,`user_id` text,`task_id` text,`kind` text,`url` text,`payload` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `route_attempts` (`id` text,`task_id` text,`route_run` integer,`attempt_number` integer,`logical_model_id` text,`logical_model_revision_id` text,`route_id` text,`channel_model_id` text,`channel_id` text,`status` text,`dispatch_state` text,`provider_request_id` text,`failure_code` text,`failure_message` text,`started_at` datetime,`completed_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `shot_artifacts` (`id` text,`project_id` text,`unit_id` text,`shot_id` text,`revision_id` text,`task_id` text,`type` text,`version` integer,`resource_id` text,`status` text,`selected` numeric,`metadata_json` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `shot_asset_references` (`id` text,`shot_id` text,`asset_version_id` text,`role` text,`status` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `shot_revisions` (`id` text,`shot_id` text,`version` integer,`plot_description` text,`action` text,`dialogue` text,`shot_size` text,`camera_angle` text,`camera_movement` text,`duration_ms` integer,`image_prompt` text,`video_prompt` text,`negative_prompt` text,`continuity_notes` text,`action_beats_json` text,`created_by` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `shots` (`id` text,`project_id` text,`unit_id` text,`current_revision_id` text,`title` text,`description` text,`position` integer,`duration_ms` integer,`status` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `skill_files` (`id` text,`skill_version_id` text,`path` text,`kind` text,`mime_type` text,`size` integer,`sha256` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `skill_versions` (`id` text,`skill_id` text,`version_label` text,`content_hash` text,`entry_path` text,`package_key` text,`file_count` integer,`total_bytes` integer,`source_commit` text,`market_release_json` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `skills` (`id` text,`owner_id` text,`author_name` text,`author_avatar_url` text,`name` text,`description` text,`instruction` text,`current_version_id` text,`version_label` text,`content_hash` text,`file_count` integer,`total_bytes` integer,`source_type` text,`source_url` text,`source_ref` text,`source_subdir` text,`source_commit` text,`sync_status` text,`sync_error` text,`auto_update` numeric,`last_checked_at` datetime,`last_synced_at` datetime,`status` integer,`source` integer,`tag` text,`sort_weight` integer,`is_private` numeric,`markdown_url` text,`showcase_media_json` text,`extra_info` text,`initial_like_count` integer,`initial_added_count` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `style_profiles` (`id` text,`user_id` text,`name` text,`description` text,`cover_url` text,`tags_json` text,`profile_json` text,`favorite` numeric,`last_used_at` datetime,`revision` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `system_settings` (`key` text,`value_json` text,`updated_by` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`key`));

CREATE TABLE `task_logs` (`id` text,`user_id` text,`task_id` text,`trace_id` text,`request_id` text,`level` text,`message` text,`payload` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `task_text_delta` (`id` text,`user_id` text,`task_id` text,`sequence` integer,`content` text,`byte_count` integer,`created_at` datetime,`expires_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `tasks` (`creation_submission_id` text,`id` text,`user_id` text,`trace_id` text,`request_id` text,`project_id` text,`client_operation_id` text,`client_operation_hash` text,`type` text,`status` text,`stage` text,`progress` integer,`prompt` text,`operation` text,`provider` text,`model` text,`logical_model_id` text,`logical_model_revision_id` text,`route_id` text,`channel_model_id` text,`route_run` integer,`provider_request_id` text,`provider_cancel_status` text,`provider_cancel_error` text,`provider_cancel_attempts` integer,`provider_cancel_requested_at` datetime,`provider_cancelled_at` datetime,`provider_cancel_next_check_at` datetime,`poll_stage` text,`next_poll_at` datetime,`lease_owner` text,`lease_expires_at` datetime,`input_json` text,`result_json` text,`text_draft` text,`error` text,`error_code` text,`recovery_outcome` text,`failure_diagnostics` text,`attempts` integer,`started_at` datetime,`completed_at` datetime,`created_at` datetime,`updated_at` datetime,`workflow_source_cipher` text,`beef_usage_state` text,`beef_billing_state` text,`beef_reconcile_deadline` text,`image_job_id` text,PRIMARY KEY (`id`));

CREATE TABLE `team_canvas_copy_receipts` (`id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`operation_id` text NOT NULL,`request_hash` text NOT NULL,`source_canvas_id` text NOT NULL,`target_canvas_id` text NOT NULL,`result_json` text NOT NULL,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `team_canvas_imports` (`id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`operation_id` text NOT NULL,`content_hash` text NOT NULL,`status` text NOT NULL,`result_json` text NOT NULL,`staging_json` text NOT NULL,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `team_canvas_storyboard_runs` (`id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`operation_id` text NOT NULL,`canvas_id` text NOT NULL,`node_id` text NOT NULL,`canvas_revision` integer NOT NULL,`context_hash` text NOT NULL,`rows_hash` text NOT NULL,`charge_id` text NOT NULL,`task_id` text NOT NULL,`applied_revision` integer NOT NULL DEFAULT 0,`result_hash` text NOT NULL DEFAULT "",`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `team_skill_grants` (`id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`skill_id` text NOT NULL,`version_id` text NOT NULL,`content_hash` text NOT NULL,`revision` integer NOT NULL,`active` numeric NOT NULL,`updated_by` text NOT NULL,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `team_transcription_quotes` (`id` text,`team_id` text NOT NULL,`member_id` text NOT NULL,`operation_id` text NOT NULL,`canvas_id` text NOT NULL,`node_id` text NOT NULL,`resource_id` text NOT NULL,`canvas_revision` integer NOT NULL,`resource_fingerprint` text NOT NULL,`source_sha256` text NOT NULL,`audio_sha256` text NOT NULL,`audio_samples` integer NOT NULL,`language` text NOT NULL,`model_id` text NOT NULL,`connection_fingerprint` text NOT NULL,`target_fingerprint` text NOT NULL,`catalog_revision` integer NOT NULL,`rate_revision` integer NOT NULL,`points_per_minute` integer NOT NULL,`points` integer NOT NULL,`expires_at` datetime NOT NULL,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `team_transcription_submissions` (`task_id` text,`charge_id` text NOT NULL,`quote_id` text NOT NULL,`team_id` text NOT NULL,`member_id` text NOT NULL,`operation_id` text NOT NULL,`canvas_id` text NOT NULL,`node_id` text NOT NULL,`route_run` integer NOT NULL,`request_hash` text NOT NULL,`quote_fingerprint` text NOT NULL,`charge_fingerprint` text NOT NULL,`state` text NOT NULL,`send_token` text NOT NULL DEFAULT "",`result_json` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`task_id`));

CREATE TABLE `user_daily_activities` (`id` text,`day` date,`user_id` text,`first_active_at` datetime,`last_active_at` datetime,`task_count` integer,`agent_message_count` integer,`canvas_active` numeric,`asset_count` integer,`resource_count` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `user_daily_upload_usages` (`id` text,`user_id` text,`day` text,`bytes` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `user_plugin_states` (`id` text,`user_id` text,`plugin_id` text,`enabled` numeric,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `user_prompt_customizations` (`id` text,`user_id` text,`operation` text,`mode` text,`content` text,`base_template_id` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `user_skill_states` (`id` text,`user_id` text,`skill_id` text,`installed_version_id` text,`auto_update` numeric,`added` numeric,`liked` numeric,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `user_upload_reservations` (`id` text,`user_id` text,`identity` text,`day` text,`size` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `voice_profiles` (`id` text,`user_id` text,`name` text,`provider` text,`voice_key` text,`language` text,`timbre` text,`sample_resource_id` text,`compatible_models_json` text,`status` text,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `workflow_instances` (`id` text,`project_id` text,`unit_id` text,`template_version_id` text,`scope` text,`status` text,`revision` integer,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `workflow_step_instances` (`id` text,`workflow_instance_id` text,`step_key` text,`name` text,`position` integer,`status` text,`input_json` text,`output_json` text,`error` text,`started_at` datetime,`completed_at` datetime,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `workflow_step_tasks` (`id` text,`workflow_step_id` text,`task_id` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `workflow_template_versions` (`id` text,`template_key` text,`name` text,`version` integer,`definition_json` text,`created_at` datetime,PRIMARY KEY (`id`));

CREATE TABLE `workspaces` (`id` text,`name` text NOT NULL,`created_at` datetime,`updated_at` datetime,PRIMARY KEY (`id`));

CREATE INDEX `idx_agent_lessons_author_status` ON `agent_lessons`(`author_user_id`,`status`);

CREATE INDEX `idx_agent_lessons_author_user_id` ON `agent_lessons`(`author_user_id`);

CREATE INDEX `idx_agent_lessons_category` ON `agent_lessons`(`category`);

CREATE INDEX `idx_agent_lessons_status` ON `agent_lessons`(`status`);

CREATE INDEX `idx_agent_lessons_topic` ON `agent_lessons`(`topic`);

CREATE INDEX `idx_agent_memory_settings_compact_interval` ON `agent_memory_settings`(`compact_interval`);

CREATE INDEX `idx_agent_memory_settings_compact_task_id` ON `agent_memory_settings`(`compact_task_id`);

CREATE INDEX `idx_agent_memory_settings_last_status` ON `agent_memory_settings`(`last_status`);

CREATE INDEX `idx_agent_op_records_turn_id` ON `agent_op_records`(`turn_id`);

CREATE INDEX `idx_agent_profiles_hash` ON `agent_profiles`(`hash`);

CREATE UNIQUE INDEX `idx_agent_profiles_scope` ON `agent_profiles`(`user_id`,`scope`,`project_id`,`canvas_id`);

CREATE INDEX `idx_agent_profiles_user_id` ON `agent_profiles`(`user_id`);

CREATE INDEX `idx_api_call_logs_capability` ON `api_call_logs`(`capability`);

CREATE INDEX `idx_api_call_logs_channel_id` ON `api_call_logs`(`channel_id`);

CREATE INDEX `idx_api_call_logs_created_at` ON `api_call_logs`(`created_at`);

CREATE INDEX `idx_api_call_logs_error_code` ON `api_call_logs`(`error_code`);

CREATE INDEX `idx_api_call_logs_request_id` ON `api_call_logs`(`request_id`);

CREATE INDEX `idx_api_call_logs_request_kind` ON `api_call_logs`(`request_kind`);

CREATE INDEX `idx_api_call_logs_source` ON `api_call_logs`(`source`);

CREATE INDEX `idx_api_call_logs_status` ON `api_call_logs`(`status`);

CREATE INDEX `idx_api_call_logs_task_id` ON `api_call_logs`(`task_id`);

CREATE INDEX `idx_api_call_logs_trace_id` ON `api_call_logs`(`trace_id`);

CREATE INDEX `idx_api_call_logs_user_id` ON `api_call_logs`(`user_id`);

CREATE INDEX `idx_api_logs_channel_created` ON `api_call_logs`(`channel_id`,`created_at`);

CREATE INDEX `idx_api_logs_model_created` ON `api_call_logs`(`model`,`created_at`);

CREATE INDEX `idx_api_logs_status_created` ON `api_call_logs`(`status`,`created_at`);

CREATE INDEX `idx_api_logs_user_created` ON `api_call_logs`(`user_id`,`created_at`);

CREATE UNIQUE INDEX `idx_ark_private_asset_binding_resource_project` ON `ark_private_asset_bindings`(`resource_id`,`project_name`);

CREATE INDEX `idx_ark_private_asset_bindings_ark_asset_id` ON `ark_private_asset_bindings`(`ark_asset_id`);

CREATE INDEX `idx_ark_private_asset_bindings_asset_group_id` ON `ark_private_asset_bindings`(`asset_group_id`);

CREATE INDEX `idx_ark_private_asset_bindings_resource_id` ON `ark_private_asset_bindings`(`resource_id`);

CREATE INDEX `idx_ark_private_asset_bindings_status` ON `ark_private_asset_bindings`(`status`);

CREATE INDEX `idx_ark_private_asset_bindings_user_id` ON `ark_private_asset_bindings`(`user_id`);

CREATE UNIQUE INDEX `idx_art_run_identity` ON `dxtv_team_art_critique_runs`(`team_id`,`client_run_id`);

CREATE UNIQUE INDEX `idx_art_run_stage` ON `dxtv_team_art_critique_stages`(`run_id`,`name`);

CREATE UNIQUE INDEX `idx_art_stage_charge` ON `dxtv_team_art_critique_stages`(`charge_id`);

CREATE UNIQUE INDEX `idx_art_stage_operation` ON `dxtv_team_art_critique_stages`(`team_id`,`operation_id`);

CREATE UNIQUE INDEX `idx_art_stage_task` ON `dxtv_team_art_critique_stages`(`task_id`);

CREATE INDEX `idx_asset_folders_position` ON `asset_folders`(`position`);

CREATE INDEX `idx_asset_folders_user_id` ON `asset_folders`(`user_id`);

CREATE UNIQUE INDEX `idx_asset_folders_user_name` ON `asset_folders`(`user_id`,`name_key`);

CREATE INDEX `idx_asset_representations_asset_version_id` ON `asset_representations`(`asset_version_id`);

CREATE INDEX `idx_asset_representations_media_type` ON `asset_representations`(`media_type`);

CREATE INDEX `idx_asset_representations_resource_id` ON `asset_representations`(`resource_id`);

CREATE INDEX `idx_asset_representations_role` ON `asset_representations`(`role`);

CREATE INDEX `idx_asset_representations_task_id` ON `asset_representations`(`task_id`);

CREATE UNIQUE INDEX `idx_asset_representations_task_role` ON `asset_representations`(`task_id`,`role`);

CREATE UNIQUE INDEX `idx_asset_representations_version_role` ON `asset_representations`(`asset_version_id`,`role`);

CREATE INDEX `idx_asset_versions_asset_id` ON `asset_versions`(`asset_id`);

CREATE UNIQUE INDEX `idx_asset_versions_number` ON `asset_versions`(`asset_id`,`version`);

CREATE INDEX `idx_asset_versions_status` ON `asset_versions`(`status`);

CREATE INDEX `idx_assets_category` ON `assets`(`category`);

CREATE INDEX `idx_assets_folder_id` ON `assets`(`folder_id`);

CREATE INDEX `idx_assets_kind` ON `assets`(`kind`);

CREATE INDEX `idx_assets_primary_version_id` ON `assets`(`primary_version_id`);

CREATE INDEX `idx_assets_status` ON `assets`(`status`);

CREATE INDEX `idx_assets_user_id` ON `assets`(`user_id`);

CREATE INDEX `idx_assets_user_updated` ON `assets`(`user_id`,`updated_at`);

CREATE INDEX `idx_assistant_continuation_scope` ON `assistant_continuations`(`user_id`,`canvas_id`,`session_id`);

CREATE UNIQUE INDEX `idx_assistant_continuation_turn` ON `assistant_continuations`(`turn_id`);

CREATE INDEX `idx_assistant_turns_user_canvas` ON `assistant_turns`(`user_id`,`canvas_id`);

CREATE INDEX `idx_canvas_drawings_canvas` ON `canvas_drawings`(`canvas_id`);

CREATE INDEX `idx_canvas_library_folders_user` ON `canvas_library_folders`(`user_id`);

CREATE INDEX `idx_canvas_projects_library_folder` ON `canvas_projects`(`user_id`,`library_folder_id`);

CREATE INDEX `idx_canvas_projects_project_id` ON `canvas_projects`(`project_id`);

CREATE INDEX `idx_canvas_projects_user_id` ON `canvas_projects`(`user_id`);

CREATE INDEX `idx_canvas_projects_user_project_updated` ON `canvas_projects`(`user_id`,`project_id`,`updated_at`);

CREATE INDEX `idx_canvas_projects_user_updated` ON `canvas_projects`(`user_id`,`updated_at`);

CREATE INDEX `idx_canvas_snapshot_created` ON `canvas_snapshots`(`canvas_id`,`created_at`);

CREATE INDEX `idx_canvas_snapshot_resources_resource_id` ON `canvas_snapshot_resources`(`resource_id`);

CREATE UNIQUE INDEX `idx_canvas_snapshot_revision` ON `canvas_snapshots`(`canvas_id`,`revision`);

CREATE INDEX `idx_canvas_snapshots_user_id` ON `canvas_snapshots`(`user_id`);

CREATE INDEX `idx_canvas_unit_links_canvas_id` ON `canvas_unit_links`(`canvas_id`);

CREATE INDEX `idx_canvas_unit_links_project_id` ON `canvas_unit_links`(`project_id`);

CREATE INDEX `idx_canvas_unit_links_project_unit` ON `canvas_unit_links`(`project_id`,`unit_id`);

CREATE UNIQUE INDEX `idx_canvas_unit_links_unique` ON `canvas_unit_links`(`project_id`,`canvas_id`,`unit_id`);

CREATE INDEX `idx_canvas_unit_links_unit_id` ON `canvas_unit_links`(`unit_id`);

CREATE UNIQUE INDEX `idx_canvas_workflow_operation` ON `canvas_workflow_runs`(`user_id`,`client_operation_id`);

CREATE INDEX `idx_canvas_workflow_resources_resource_id` ON `canvas_workflow_resources`(`resource_id`);

CREATE INDEX `idx_canvas_workflow_resources_user_id` ON `canvas_workflow_resources`(`user_id`);

CREATE INDEX `idx_canvas_workflow_revisions_user_id` ON `canvas_workflow_revisions`(`user_id`);

CREATE INDEX `idx_canvas_workflow_runs_status` ON `canvas_workflow_runs`(`status`);

CREATE INDEX `idx_canvas_workflow_runs_template_id` ON `canvas_workflow_runs`(`template_id`);

CREATE INDEX `idx_canvas_workflow_runs_user_id` ON `canvas_workflow_runs`(`user_id`);

CREATE INDEX `idx_canvas_workflows_user_id` ON `canvas_workflows`(`user_id`);

CREATE UNIQUE INDEX `idx_channel_model_key_active` ON `channel_models`(`channel_id`,`model_key`) WHERE deleted_at IS NULL;

CREATE UNIQUE INDEX `idx_channel_model_variant_active` ON `channel_model_variants`(`channel_model_id`,`selector_key`) WHERE deleted_at IS NULL;

CREATE INDEX `idx_channel_model_variants_channel_model_id` ON `channel_model_variants`(`channel_model_id`);

CREATE INDEX `idx_channel_model_variants_deleted_at` ON `channel_model_variants`(`deleted_at`);

CREATE INDEX `idx_channel_model_variants_enabled` ON `channel_model_variants`(`enabled`);

CREATE INDEX `idx_channel_models_capability` ON `channel_models`(`capability`);

CREATE INDEX `idx_channel_models_channel_id` ON `channel_models`(`channel_id`);

CREATE INDEX `idx_channel_models_deleted_at` ON `channel_models`(`deleted_at`);

CREATE INDEX `idx_channel_models_enabled` ON `channel_models`(`enabled`);

CREATE INDEX `idx_channel_models_protocol` ON `channel_models`(`protocol`);

CREATE UNIQUE INDEX `idx_character_voice_bindings_asset_version_id` ON `character_voice_bindings`(`asset_version_id`);

CREATE INDEX `idx_character_voice_bindings_voice_profile_id` ON `character_voice_bindings`(`voice_profile_id`);

CREATE INDEX `idx_cloud_agent_canvas_mutations_canvas_id` ON `cloud_agent_canvas_mutations`(`canvas_id`);

CREATE INDEX `idx_cloud_agent_canvas_mutations_created_at` ON `cloud_agent_canvas_mutations`(`created_at`);

CREATE INDEX `idx_cloud_agent_canvas_mutations_run_id` ON `cloud_agent_canvas_mutations`(`run_id`);

CREATE INDEX `idx_cloud_agent_canvas_mutations_status` ON `cloud_agent_canvas_mutations`(`status`);

CREATE INDEX `idx_cloud_agent_canvas_mutations_step_id` ON `cloud_agent_canvas_mutations`(`step_id`);

CREATE INDEX `idx_cloud_agent_canvas_mutations_user_id` ON `cloud_agent_canvas_mutations`(`user_id`);

CREATE INDEX `idx_cloud_agent_executions_cleanup_pending` ON `cloud_agent_executions`(`cleanup_pending`);

CREATE INDEX `idx_cloud_agent_executions_status` ON `cloud_agent_executions`(`status`);

CREATE INDEX `idx_cloud_agent_executions_user_id` ON `cloud_agent_executions`(`user_id`);

CREATE UNIQUE INDEX `idx_creation_client` ON `creation_runs`(`user_id`,`client_key`);

CREATE UNIQUE INDEX idx_creation_conversations_user_import ON creation_conversations(user_id, import_operation_id) WHERE import_operation_id IS NOT NULL AND import_operation_id != '';

CREATE INDEX idx_creation_conversations_user_updated ON creation_conversations(user_id, updated_at);

CREATE UNIQUE INDEX `idx_creation_item` ON `creation_submissions`(`run_id`,`item_key`);

CREATE INDEX `idx_creation_runs_user_id` ON `creation_runs`(`user_id`);

CREATE UNIQUE INDEX `idx_creation_submissions_task_id` ON `creation_submissions`(`task_id`);

CREATE INDEX `idx_creation_submissions_user_id` ON `creation_submissions`(`user_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_assistant_model_calls_charge_id` ON `dxtv_team_assistant_model_calls`(`charge_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_assistant_model_calls_task_id` ON `dxtv_team_assistant_model_calls`(`task_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_batch_op` ON `dxtv_team_generation_batches`(`team_id`,`operation_id`);

CREATE INDEX `idx_dxtv_team_canvas_workflow_revisions_team_id` ON `dxtv_team_canvas_workflow_revisions`(`team_id`);

CREATE INDEX `idx_dxtv_team_canvas_workflow_run_steps_status` ON `dxtv_team_canvas_workflow_run_steps`(`status`);

CREATE INDEX `idx_dxtv_team_canvas_workflow_runs_status` ON `dxtv_team_canvas_workflow_runs`(`status`);

CREATE INDEX `idx_dxtv_team_canvas_workflow_runs_team_id` ON `dxtv_team_canvas_workflow_runs`(`team_id`);

CREATE INDEX `idx_dxtv_team_canvas_workflows_team_id` ON `dxtv_team_canvas_workflows`(`team_id`);

CREATE INDEX `idx_dxtv_team_generation_charges_status` ON `dxtv_team_generation_charges`(`status`);

CREATE UNIQUE INDEX `idx_dxtv_team_generation_charges_task_id` ON `dxtv_team_generation_charges`(`task_id`);

CREATE INDEX `idx_dxtv_team_generation_charges_team_id` ON `dxtv_team_generation_charges`(`team_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_generation_op` ON `dxtv_team_generation_charges`(`team_id`,`operation_id`);

CREATE INDEX `idx_dxtv_team_group_members_member_id` ON `dxtv_team_group_members`(`member_id`);

CREATE INDEX `idx_dxtv_team_groups_team_id` ON `dxtv_team_groups`(`team_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_invitations_secret_hash` ON `dxtv_team_invitations`(`secret_hash`);

CREATE INDEX `idx_dxtv_team_invitations_team_id` ON `dxtv_team_invitations`(`team_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_member_login` ON `dxtv_team_members`(`team_id`,`login`);

CREATE INDEX `idx_dxtv_team_member_point_limits_team_id` ON `dxtv_team_member_point_limits`(`team_id`);

CREATE INDEX `idx_dxtv_team_members_team_id` ON `dxtv_team_members`(`team_id`);

CREATE INDEX `idx_dxtv_team_members_user_id` ON `dxtv_team_members`(`user_id`);

CREATE INDEX `idx_dxtv_team_point_events_team_id` ON `dxtv_team_point_events`(`team_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_point_operation` ON `dxtv_team_point_events`(`team_id`,`operation_id`);

CREATE INDEX `idx_dxtv_team_sessions_member_id` ON `dxtv_team_sessions`(`member_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_text_submissions_charge_id` ON `dxtv_team_text_submissions`(`charge_id`);

CREATE INDEX `idx_dxtv_team_text_submissions_state` ON `dxtv_team_text_submissions`(`state`);

CREATE INDEX `idx_dxtv_team_text_submissions_team_id` ON `dxtv_team_text_submissions`(`team_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_upscale_submissions_charge_id` ON `dxtv_team_upscale_submissions`(`charge_id`);

CREATE INDEX `idx_dxtv_team_user_sessions_user_id` ON `dxtv_team_user_sessions`(`user_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_users_login` ON `dxtv_team_users`(`login`);

CREATE UNIQUE INDEX `idx_dxtv_team_wf_step_node` ON `dxtv_team_canvas_workflow_run_steps`(`team_id`,`run_id`,`node_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_wf_step_operation` ON `dxtv_team_canvas_workflow_run_steps`(`team_id`,`step_operation_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_wf_step_sequence` ON `dxtv_team_canvas_workflow_run_steps`(`team_id`,`run_id`,`sequence`);

CREATE INDEX `idx_dxtv_team_workflow_instance` ON `dxtv_team_canvas_workflow_runs`(`canvas_id`,`instance_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_workflow_run_intent` ON `dxtv_team_canvas_workflow_runs`(`team_id`,`member_id`,`client_operation_id`);

CREATE UNIQUE INDEX `idx_dxtv_team_workflow_run_step` ON `dxtv_team_canvas_workflow_runs`(`team_id`,`step_operation_id`);

CREATE INDEX `idx_dxtv_teams_workspace_id` ON `dxtv_teams`(`workspace_id`);

CREATE INDEX `idx_image_submissions_task_id` ON `image_submissions`(`task_id`);

CREATE INDEX `idx_image_submissions_user_id` ON `image_submissions`(`user_id`);

CREATE INDEX `idx_logical_model_revisions_created_by` ON `logical_model_revisions`(`created_by`);

CREATE INDEX `idx_logical_model_revisions_logical_model_id` ON `logical_model_revisions`(`logical_model_id`);

CREATE INDEX `idx_logical_model_routes_channel_model_id` ON `logical_model_routes`(`channel_model_id`);

CREATE INDEX `idx_logical_model_routes_enabled` ON `logical_model_routes`(`enabled`);

CREATE INDEX `idx_logical_model_routes_logical_model_revision_id` ON `logical_model_routes`(`logical_model_revision_id`);

CREATE INDEX `idx_logical_model_routes_priority` ON `logical_model_routes`(`priority`);

CREATE INDEX `idx_logical_models_active_revision_id` ON `logical_models`(`active_revision_id`);

CREATE INDEX `idx_logical_models_archived_at` ON `logical_models`(`archived_at`);

CREATE INDEX `idx_logical_models_capability` ON `logical_models`(`capability`);

CREATE UNIQUE INDEX `idx_logical_models_code` ON `logical_models`(`code`) WHERE archived_at IS NULL;

CREATE INDEX `idx_logical_models_enabled` ON `logical_models`(`enabled`);

CREATE INDEX `idx_logical_models_sort_order` ON `logical_models`(`sort_order`);

CREATE INDEX `idx_logical_models_source_channel_model_id` ON `logical_models`(`source_channel_model_id`);

CREATE UNIQUE INDEX `idx_logical_revision_version` ON `logical_model_revisions`(`logical_model_id`,`version`);

CREATE UNIQUE INDEX `idx_logical_route_member` ON `logical_model_routes`(`logical_model_revision_id`,`channel_model_id`);

CREATE INDEX `idx_model_channels_deleted_at` ON `model_channels`(`deleted_at`);

CREATE INDEX `idx_model_channels_enabled` ON `model_channels`(`enabled`);

CREATE INDEX `idx_model_channels_scope` ON `model_channels`(`scope`);

CREATE INDEX `idx_model_channels_user_id` ON `model_channels`(`user_id`);

CREATE INDEX `idx_plugin_platform_states_available` ON `plugin_platform_states`(`available`);

CREATE INDEX `idx_plugin_platform_states_updated_by` ON `plugin_platform_states`(`updated_by`);

CREATE UNIQUE INDEX `idx_production_task_context` ON `production_task_links`(`task_id`,`shot_id`,`artifact_type`);

CREATE INDEX `idx_production_task_links_artifact_type` ON `production_task_links`(`artifact_type`);

CREATE INDEX `idx_production_task_links_canvas_id` ON `production_task_links`(`canvas_id`);

CREATE INDEX `idx_production_task_links_project_id` ON `production_task_links`(`project_id`);

CREATE INDEX `idx_production_task_links_shot_id` ON `production_task_links`(`shot_id`);

CREATE INDEX `idx_production_task_links_task_id` ON `production_task_links`(`task_id`);

CREATE INDEX `idx_production_task_links_unit_id` ON `production_task_links`(`unit_id`);

CREATE INDEX `idx_production_task_links_workflow_step_id` ON `production_task_links`(`workflow_step_id`);

CREATE INDEX `idx_project_asset_candidates_category` ON `project_asset_candidates`(`category`);

CREATE INDEX `idx_project_asset_candidates_name_key` ON `project_asset_candidates`(`name_key`);

CREATE INDEX `idx_project_asset_candidates_project_id` ON `project_asset_candidates`(`project_id`);

CREATE INDEX `idx_project_asset_candidates_project_status_category` ON `project_asset_candidates`(`project_id`,`status`,`category`);

CREATE INDEX `idx_project_asset_candidates_project_unit_status` ON `project_asset_candidates`(`project_id`,`unit_id`,`status`);

CREATE INDEX `idx_project_asset_candidates_resolved_asset_id` ON `project_asset_candidates`(`resolved_asset_id`);

CREATE INDEX `idx_project_asset_candidates_shot_id` ON `project_asset_candidates`(`shot_id`);

CREATE INDEX `idx_project_asset_candidates_source` ON `project_asset_candidates`(`source`);

CREATE INDEX `idx_project_asset_candidates_status` ON `project_asset_candidates`(`status`);

CREATE INDEX `idx_project_asset_candidates_unit_id` ON `project_asset_candidates`(`unit_id`);

CREATE INDEX `idx_project_asset_folders_parent_id` ON `project_asset_folders`(`parent_id`);

CREATE INDEX `idx_project_asset_folders_position` ON `project_asset_folders`(`position`);

CREATE INDEX `idx_project_asset_folders_project_id` ON `project_asset_folders`(`project_id`);

CREATE UNIQUE INDEX `idx_project_asset_folders_sibling_name` ON `project_asset_folders`(`project_id`,`parent_id`,`name_key`);

CREATE INDEX `idx_project_asset_links_asset_id` ON `project_asset_links`(`asset_id`);

CREATE INDEX `idx_project_asset_links_folder_id` ON `project_asset_links`(`folder_id`);

CREATE INDEX `idx_project_asset_links_position` ON `project_asset_links`(`position`);

CREATE INDEX `idx_project_asset_links_project_folder_position` ON `project_asset_links`(`project_id`,`folder_id`,`position`);

CREATE INDEX `idx_project_asset_links_project_id` ON `project_asset_links`(`project_id`);

CREATE UNIQUE INDEX `idx_project_asset_links_unique` ON `project_asset_links`(`project_id`,`asset_id`);

CREATE INDEX `idx_project_folders_parent_id` ON `project_folders`(`parent_id`);

CREATE INDEX `idx_project_folders_user_id` ON `project_folders`(`user_id`);

CREATE UNIQUE INDEX `idx_project_folders_user_name` ON `project_folders`(`user_id`,`name`);

CREATE INDEX `idx_project_units_kind` ON `project_units`(`kind`);

CREATE INDEX `idx_project_units_parent_id` ON `project_units`(`parent_id`);

CREATE INDEX `idx_project_units_project_id` ON `project_units`(`project_id`);

CREATE INDEX `idx_project_units_project_position` ON `project_units`(`project_id`,`position`);

CREATE INDEX `idx_project_units_status` ON `project_units`(`status`);

CREATE INDEX `idx_projects_cover_resource_id` ON `projects`(`cover_resource_id`);

CREATE INDEX `idx_projects_folder_id` ON `projects`(`folder_id`);

CREATE INDEX `idx_projects_status` ON `projects`(`status`);

CREATE INDEX `idx_projects_type` ON `projects`(`type`);

CREATE INDEX `idx_projects_updated_at` ON `projects`(`updated_at`);

CREATE INDEX `idx_projects_user_id` ON `projects`(`user_id`);

CREATE UNIQUE INDEX `idx_projects_user_name` ON `projects`(`user_id`,`name`);

CREATE INDEX `idx_prompt_template_active` ON `prompt_templates`(`enabled`);

CREATE UNIQUE INDEX `idx_prompt_template_operation_version` ON `prompt_templates`(`operation`,`version`);

CREATE INDEX `idx_prompt_templates_created_by` ON `prompt_templates`(`created_by`);

CREATE INDEX `idx_prompt_templates_enabled` ON `prompt_templates`(`enabled`);

CREATE INDEX `idx_prompt_templates_operation` ON `prompt_templates`(`operation`);

CREATE INDEX `idx_resource_deletion_jobs_due` ON `resource_deletion_jobs`(`status`,`next_attempt_at`);

CREATE INDEX `idx_resource_deletion_jobs_lease_expires_at` ON `resource_deletion_jobs`(`lease_expires_at`);

CREATE INDEX `idx_resource_deletion_jobs_lease_owner` ON `resource_deletion_jobs`(`lease_owner`);

CREATE INDEX `idx_resource_deletion_jobs_object_key` ON `resource_deletion_jobs`(`object_key`);

CREATE INDEX `idx_resource_deletion_jobs_resource_id` ON `resource_deletion_jobs`(`resource_id`);

CREATE INDEX `idx_resource_deletion_jobs_storage_setting_id` ON `resource_deletion_jobs`(`storage_setting_id`);

CREATE INDEX `idx_resource_deletion_jobs_user_id` ON `resource_deletion_jobs`(`user_id`);

CREATE INDEX `idx_resources_kind` ON `resources`(`kind`);

CREATE INDEX `idx_resources_object_key` ON `resources`(`object_key`);

CREATE INDEX `idx_resources_playback_status` ON `resources`(`playback_status`);

CREATE INDEX `idx_resources_status` ON `resources`(`status`);

CREATE INDEX `idx_resources_storage_setting_id` ON `resources`(`storage_setting_id`);

CREATE INDEX `idx_resources_user_created` ON `resources`(`user_id`,`created_at`);

CREATE INDEX `idx_resources_user_id` ON `resources`(`user_id`);

CREATE UNIQUE INDEX `idx_resources_user_upload_key` ON `resources`(`user_id`,`upload_key`);

CREATE INDEX `idx_results_task_id` ON `results`(`task_id`);

CREATE INDEX `idx_results_user_id` ON `results`(`user_id`);

CREATE UNIQUE INDEX `idx_route_attempt_run_number` ON `route_attempts`(`task_id`,`route_run`,`attempt_number`);

CREATE INDEX `idx_route_attempts_channel_id` ON `route_attempts`(`channel_id`);

CREATE INDEX `idx_route_attempts_channel_model_id` ON `route_attempts`(`channel_model_id`);

CREATE INDEX `idx_route_attempts_dispatch_state` ON `route_attempts`(`dispatch_state`);

CREATE INDEX `idx_route_attempts_logical_model_id` ON `route_attempts`(`logical_model_id`);

CREATE INDEX `idx_route_attempts_logical_model_revision_id` ON `route_attempts`(`logical_model_revision_id`);

CREATE INDEX `idx_route_attempts_provider_request_id` ON `route_attempts`(`provider_request_id`);

CREATE INDEX `idx_route_attempts_route_id` ON `route_attempts`(`route_id`);

CREATE INDEX `idx_route_attempts_route_run` ON `route_attempts`(`route_run`);

CREATE INDEX `idx_route_attempts_status` ON `route_attempts`(`status`);

CREATE INDEX `idx_route_attempts_task_id` ON `route_attempts`(`task_id`);

CREATE INDEX `idx_shot_artifacts_project_id` ON `shot_artifacts`(`project_id`);

CREATE INDEX `idx_shot_artifacts_project_unit` ON `shot_artifacts`(`project_id`,`unit_id`);

CREATE INDEX `idx_shot_artifacts_resource_id` ON `shot_artifacts`(`resource_id`);

CREATE INDEX `idx_shot_artifacts_revision_id` ON `shot_artifacts`(`revision_id`);

CREATE INDEX `idx_shot_artifacts_selected` ON `shot_artifacts`(`selected`);

CREATE INDEX `idx_shot_artifacts_shot_id` ON `shot_artifacts`(`shot_id`);

CREATE INDEX `idx_shot_artifacts_status` ON `shot_artifacts`(`status`);

CREATE INDEX `idx_shot_artifacts_task_id` ON `shot_artifacts`(`task_id`);

CREATE INDEX `idx_shot_artifacts_type` ON `shot_artifacts`(`type`);

CREATE INDEX `idx_shot_artifacts_unit_id` ON `shot_artifacts`(`unit_id`);

CREATE UNIQUE INDEX `idx_shot_artifacts_version` ON `shot_artifacts`(`shot_id`,`type`,`version`);

CREATE UNIQUE INDEX `idx_shot_asset_reference_unique` ON `shot_asset_references`(`shot_id`,`asset_version_id`,`role`);

CREATE INDEX `idx_shot_asset_references_asset_version_id` ON `shot_asset_references`(`asset_version_id`);

CREATE INDEX `idx_shot_asset_references_role` ON `shot_asset_references`(`role`);

CREATE INDEX `idx_shot_asset_references_shot_id` ON `shot_asset_references`(`shot_id`);

CREATE INDEX `idx_shot_asset_references_status` ON `shot_asset_references`(`status`);

CREATE INDEX `idx_shot_revisions_created_by` ON `shot_revisions`(`created_by`);

CREATE INDEX `idx_shot_revisions_shot_id` ON `shot_revisions`(`shot_id`);

CREATE UNIQUE INDEX `idx_shot_revisions_version` ON `shot_revisions`(`shot_id`,`version`);

CREATE INDEX `idx_shots_current_revision_id` ON `shots`(`current_revision_id`);

CREATE INDEX `idx_shots_project_id` ON `shots`(`project_id`);

CREATE INDEX `idx_shots_project_unit_position` ON `shots`(`project_id`,`unit_id`,`position`);

CREATE INDEX `idx_shots_status` ON `shots`(`status`);

CREATE INDEX `idx_shots_unit_id` ON `shots`(`unit_id`);

CREATE INDEX `idx_skill_files_kind` ON `skill_files`(`kind`);

CREATE INDEX `idx_skill_files_skill_version_id` ON `skill_files`(`skill_version_id`);

CREATE UNIQUE INDEX `idx_skill_version_file_path` ON `skill_files`(`skill_version_id`,`path`);

CREATE INDEX `idx_skill_versions_content_hash` ON `skill_versions`(`content_hash`);

CREATE INDEX `idx_skill_versions_created_at` ON `skill_versions`(`created_at`);

CREATE INDEX `idx_skill_versions_skill_id` ON `skill_versions`(`skill_id`);

CREATE INDEX `idx_skills_author_name` ON `skills`(`author_name`);

CREATE INDEX `idx_skills_auto_update` ON `skills`(`auto_update`);

CREATE INDEX `idx_skills_content_hash` ON `skills`(`content_hash`);

CREATE INDEX `idx_skills_created_at` ON `skills`(`created_at`);

CREATE INDEX `idx_skills_current_version_id` ON `skills`(`current_version_id`);

CREATE INDEX `idx_skills_is_private` ON `skills`(`is_private`);

CREATE INDEX `idx_skills_name` ON `skills`(`name`);

CREATE INDEX `idx_skills_owner_id` ON `skills`(`owner_id`);

CREATE INDEX `idx_skills_sort_weight` ON `skills`(`sort_weight`);

CREATE INDEX `idx_skills_source` ON `skills`(`source`);

CREATE INDEX `idx_skills_source_type` ON `skills`(`source_type`);

CREATE INDEX `idx_skills_status` ON `skills`(`status`);

CREATE INDEX `idx_skills_sync_status` ON `skills`(`sync_status`);

CREATE INDEX `idx_skills_tag` ON `skills`(`tag`);

CREATE INDEX `idx_skills_updated_at` ON `skills`(`updated_at`);

CREATE INDEX `idx_style_profiles_favorite` ON `style_profiles`(`favorite`);

CREATE INDEX `idx_style_profiles_last_used_at` ON `style_profiles`(`last_used_at`);

CREATE INDEX `idx_style_profiles_user_id` ON `style_profiles`(`user_id`);

CREATE INDEX `idx_style_profiles_user_updated` ON `style_profiles`(`user_id`,`updated_at`);

CREATE INDEX `idx_system_settings_updated_by` ON `system_settings`(`updated_by`);

CREATE INDEX `idx_task_logs_request_id` ON `task_logs`(`request_id`);

CREATE INDEX `idx_task_logs_task_id` ON `task_logs`(`task_id`);

CREATE INDEX `idx_task_logs_trace_id` ON `task_logs`(`trace_id`);

CREATE INDEX `idx_task_logs_user_id` ON `task_logs`(`user_id`);

CREATE INDEX `idx_task_text_delta_expires_at` ON `task_text_delta`(`expires_at`);

CREATE INDEX `idx_task_text_delta_task_id` ON `task_text_delta`(`task_id`);

CREATE INDEX `idx_task_text_delta_user_id` ON `task_text_delta`(`user_id`);

CREATE UNIQUE INDEX `idx_task_text_deltas_sequence` ON `task_text_delta`(`task_id`,`sequence`);

CREATE INDEX `idx_task_text_deltas_user_created` ON `task_text_delta`(`user_id`,`created_at`);

CREATE INDEX `idx_tasks_channel_model_id` ON `tasks`(`channel_model_id`);

CREATE INDEX `idx_tasks_claim` ON `tasks`(`status`,`lease_expires_at`,`created_at`);

CREATE UNIQUE INDEX `idx_tasks_creation_submission_id` ON `tasks`(`creation_submission_id`);

CREATE INDEX `idx_tasks_lease_expires_at` ON `tasks`(`lease_expires_at`);

CREATE INDEX `idx_tasks_lease_owner` ON `tasks`(`lease_owner`);

CREATE INDEX `idx_tasks_logical_model_id` ON `tasks`(`logical_model_id`);

CREATE INDEX `idx_tasks_logical_model_revision_id` ON `tasks`(`logical_model_revision_id`);

CREATE INDEX `idx_tasks_next_poll_at` ON `tasks`(`next_poll_at`);

CREATE INDEX `idx_tasks_project_id` ON `tasks`(`project_id`);

CREATE INDEX `idx_tasks_provider_cancel` ON `tasks`(`status`,`provider_cancel_status`,`provider_cancel_next_check_at`);

CREATE INDEX `idx_tasks_provider_cancel_status` ON `tasks`(`provider_cancel_status`);

CREATE INDEX `idx_tasks_provider_request_id` ON `tasks`(`provider_request_id`);

CREATE INDEX `idx_tasks_request_id` ON `tasks`(`request_id`);

CREATE INDEX `idx_tasks_route_id` ON `tasks`(`route_id`);

CREATE INDEX `idx_tasks_route_run` ON `tasks`(`route_run`);

CREATE INDEX `idx_tasks_status` ON `tasks`(`status`);

CREATE INDEX `idx_tasks_status_created` ON `tasks`(`status`,`created_at`);

CREATE INDEX `idx_tasks_trace_id` ON `tasks`(`trace_id`);

CREATE INDEX `idx_tasks_type` ON `tasks`(`type`);

CREATE UNIQUE INDEX `idx_tasks_user_client_op` ON `tasks`(`user_id`,`client_operation_id`);

CREATE INDEX `idx_tasks_user_created` ON `tasks`(`user_id`,`created_at`);

CREATE INDEX `idx_tasks_user_id` ON `tasks`(`user_id`);

CREATE INDEX `idx_tasks_user_project_created` ON `tasks`(`user_id`,`project_id`,`created_at`);

CREATE INDEX `idx_team_assistant_call_scope` ON `dxtv_team_assistant_model_calls`(`team_id`,`member_id`);

CREATE INDEX `idx_team_assistant_turn_scope` ON `dxtv_team_assistant_turns`(`team_id`,`member_id`,`canvas_id`);

CREATE UNIQUE INDEX `idx_team_canvas_copy_operation` ON `team_canvas_copy_receipts`(`team_id`,`member_id`,`operation_id`);

CREATE UNIQUE INDEX `idx_team_canvas_copy_target` ON `team_canvas_copy_receipts`(`target_canvas_id`);

CREATE UNIQUE INDEX `idx_team_canvas_import_operation` ON `team_canvas_imports`(`team_id`,`member_id`,`operation_id`);

CREATE UNIQUE INDEX `idx_team_canvas_storyboard_charge` ON `team_canvas_storyboard_runs`(`charge_id`);

CREATE UNIQUE INDEX `idx_team_canvas_storyboard_operation` ON `team_canvas_storyboard_runs`(`team_id`,`operation_id`);

CREATE UNIQUE INDEX `idx_team_canvas_storyboard_task` ON `team_canvas_storyboard_runs`(`task_id`);

CREATE INDEX idx_team_ledger_member ON dxtv_team_point_events(team_id,member_id,created_at,id);

CREATE INDEX idx_team_ledger_source ON dxtv_team_point_events(team_id,source_event_id);

CREATE INDEX idx_team_ledger_time ON dxtv_team_point_events(team_id,created_at,id);

CREATE INDEX `idx_team_skill_grant_active` ON `team_skill_grants`(`team_id`,`member_id`,`active`);

CREATE UNIQUE INDEX `idx_team_skill_grant_scope` ON `team_skill_grants`(`team_id`,`member_id`,`skill_id`);

CREATE UNIQUE INDEX `idx_team_transcription_operation` ON `team_transcription_submissions`(`team_id`,`member_id`,`operation_id`);

CREATE INDEX `idx_team_transcription_quote_scope` ON `team_transcription_quotes`(`team_id`,`member_id`,`canvas_id`);

CREATE INDEX `idx_team_transcription_quotes_expires_at` ON `team_transcription_quotes`(`expires_at`);

CREATE INDEX `idx_team_transcription_state` ON `team_transcription_submissions`(`team_id`,`state`);

CREATE UNIQUE INDEX `idx_team_transcription_submissions_charge_id` ON `team_transcription_submissions`(`charge_id`);

CREATE UNIQUE INDEX `idx_team_transcription_submissions_quote_id` ON `team_transcription_submissions`(`quote_id`);

CREATE INDEX `idx_user_daily_activities_day` ON `user_daily_activities`(`day`);

CREATE INDEX `idx_user_daily_activities_user_id` ON `user_daily_activities`(`user_id`);

CREATE UNIQUE INDEX `idx_user_daily_activity_day_user` ON `user_daily_activities`(`day`,`user_id`);

CREATE UNIQUE INDEX `idx_user_daily_upload_day` ON `user_daily_upload_usages`(`user_id`,`day`);

CREATE INDEX `idx_user_daily_upload_usages_day` ON `user_daily_upload_usages`(`day`);

CREATE INDEX `idx_user_daily_upload_usages_user_id` ON `user_daily_upload_usages`(`user_id`);

CREATE UNIQUE INDEX `idx_user_plugin_state_user_plugin` ON `user_plugin_states`(`user_id`,`plugin_id`);

CREATE INDEX `idx_user_plugin_states_enabled` ON `user_plugin_states`(`enabled`);

CREATE INDEX `idx_user_plugin_states_plugin_id` ON `user_plugin_states`(`plugin_id`);

CREATE INDEX `idx_user_plugin_states_user_id` ON `user_plugin_states`(`user_id`);

CREATE INDEX `idx_user_prompt_customizations_base_template_id` ON `user_prompt_customizations`(`base_template_id`);

CREATE INDEX `idx_user_prompt_customizations_operation` ON `user_prompt_customizations`(`operation`);

CREATE INDEX `idx_user_prompt_customizations_user_id` ON `user_prompt_customizations`(`user_id`);

CREATE UNIQUE INDEX `idx_user_prompt_operation` ON `user_prompt_customizations`(`user_id`,`operation`);

CREATE UNIQUE INDEX `idx_user_skill_state_user_skill` ON `user_skill_states`(`user_id`,`skill_id`);

CREATE INDEX `idx_user_skill_states_added` ON `user_skill_states`(`added`);

CREATE INDEX `idx_user_skill_states_installed_version_id` ON `user_skill_states`(`installed_version_id`);

CREATE INDEX `idx_user_skill_states_liked` ON `user_skill_states`(`liked`);

CREATE INDEX `idx_user_skill_states_skill_id` ON `user_skill_states`(`skill_id`);

CREATE INDEX `idx_user_skill_states_user_id` ON `user_skill_states`(`user_id`);

CREATE UNIQUE INDEX `idx_user_upload_reservation_identity` ON `user_upload_reservations`(`user_id`,`identity`);

CREATE INDEX `idx_voice_profiles_sample_resource_id` ON `voice_profiles`(`sample_resource_id`);

CREATE INDEX `idx_voice_profiles_status` ON `voice_profiles`(`status`);

CREATE INDEX `idx_voice_profiles_user_id` ON `voice_profiles`(`user_id`);

CREATE UNIQUE INDEX `idx_voice_profiles_user_provider_key` ON `voice_profiles`(`user_id`,`provider`,`voice_key`);

CREATE UNIQUE INDEX `idx_workflow_instance_scope` ON `workflow_instances`(`project_id`,`unit_id`,`template_version_id`);

CREATE INDEX `idx_workflow_instances_project_id` ON `workflow_instances`(`project_id`);

CREATE INDEX `idx_workflow_instances_scope` ON `workflow_instances`(`scope`);

CREATE INDEX `idx_workflow_instances_status` ON `workflow_instances`(`status`);

CREATE INDEX `idx_workflow_instances_template_version_id` ON `workflow_instances`(`template_version_id`);

CREATE INDEX `idx_workflow_instances_unit_id` ON `workflow_instances`(`unit_id`);

CREATE INDEX `idx_workflow_step_instances_status` ON `workflow_step_instances`(`status`);

CREATE INDEX `idx_workflow_step_instances_workflow_instance_id` ON `workflow_step_instances`(`workflow_instance_id`);

CREATE INDEX `idx_workflow_step_tasks_task_id` ON `workflow_step_tasks`(`task_id`);

CREATE UNIQUE INDEX `idx_workflow_step_tasks_unique` ON `workflow_step_tasks`(`workflow_step_id`,`task_id`);

CREATE INDEX `idx_workflow_step_tasks_workflow_step_id` ON `workflow_step_tasks`(`workflow_step_id`);

CREATE UNIQUE INDEX `idx_workflow_steps_instance_key` ON `workflow_step_instances`(`workflow_instance_id`,`step_key`);

CREATE UNIQUE INDEX `idx_workflow_template_version` ON `workflow_template_versions`(`template_key`,`version`);

INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (1, 'local-core-schema', '2026-12-25 02:50:51.8605162 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (2, 'retire-hosted-schema', '2026-12-25 02:50:51.8701589 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (3, 'task-failure-diagnostics', '2026-12-25 02:50:51.8706819 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (4, 'task-client-operation', '2026-12-25 02:50:51.8706819 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (5, 'task-client-operation-hash', '2026-12-25 02:50:51.8712148 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (6, 'agent-operation-turn-attribution', '2026-12-25 02:50:51.8733215 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (8, 'reconcile-product-agent-schema', '2026-12-25 02:50:51.8748765 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (9, 'repair-product-agent-contracts', '2026-12-25 02:50:51.8780075 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (10, 'assistant-business-turns', '2026-12-25 02:50:51.8801471 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (11, 'creation-conversations', '2026-12-25 02:50:51.8831474 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (12, 'canvas-library-drawings', '2026-12-25 02:50:51.8866635 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (13, 'upload-reservation-witness', '2026-12-25 02:50:51.887664 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (14, 'assistant-skill-version-pins', '2026-12-25 02:50:51.8887705 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (15, 'assistant-permission-and-canvas-snapshots', '2026-12-25 02:50:51.8887705 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (16, 'assistant-durable-session-binding', '2026-12-25 02:50:51.8897713 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (17, 'assistant-active-skill-context', '2026-12-25 02:50:51.8897713 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (18, 'assistant-generation-continuations', '2026-12-25 02:50:51.8918332 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (19, 'assistant-continuation-intent-fence', '2026-12-25 02:50:51.8923413 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (20, 'assistant-production-authorization', '2026-12-25 02:50:51.8933437 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (21, 'skill-market-release-metadata', '2026-12-25 02:50:51.8933437 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (22, 'canvas-reusable-workflows', '2026-12-25 02:50:51.8948502 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (23, 'canvas-workflow-source-snapshots', '2026-12-25 02:50:51.8948502 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (24, 'canvas-workflow-immutable-revisions', '2026-12-25 02:50:51.8973611 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (25, 'reconcile-preview-assistant-schema', '2026-12-25 02:50:51.8989553 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (26, 'task-recovery-outcome', '2026-12-25 02:50:51.9004603 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (27, 'task-beeftv-settlement', '2026-12-25 02:50:51.9014657 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (28, 'managed-media-query-identity', '2026-12-25 02:50:51.9014657 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (29, 'task-failure-category', '2026-12-25 02:50:51.9024653 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (30, 'team-membership', '2026-12-25 02:50:51.9049699 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (31, 'team-generation-charges', '2026-12-25 02:50:51.9072022 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (32, 'team-member-point-limits', '2026-12-25 02:50:51.9082023 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (33, 'team-image-generation-charges', '2026-12-25 02:50:51.9087073 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (34, 'team-audio-generation-charges', '2026-12-25 02:50:51.9097121 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (35, 'team-video-aspect-ratio', '2026-12-25 02:50:51.9097121 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (36, 'team-image-reference', '2026-12-25 02:50:51.9112161 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (37, 'team-video-audio', '2026-12-25 02:50:51.9112161 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (38, 'team-image-reference-snapshots', '2026-12-25 02:50:51.9122217 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (39, 'team-media-reference-snapshots', '2026-12-25 02:50:51.9139597 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (40, 'team-image-advanced-options', '2026-12-25 02:50:51.9145164 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (41, 'team-generation-batches', '2026-12-25 02:50:51.9155229 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (42, 'team-audio-advanced-options', '2026-12-25 02:50:51.9170326 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (43, 'team-image-send-fence', '2026-12-25 02:50:51.9185361 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (44, 'team-self-registration', '2026-12-25 02:50:51.9195402 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (45, 'team-canvas-workflow-templates', '2026-12-25 02:50:51.9220525 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (46, 'team-text-send-fence', '2026-12-25 02:50:51.9234588 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (47, 'team-canvas-workflow-runs', '2026-12-25 02:50:51.9244574 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (48, 'team-canvas-workflow-run-steps', '2026-12-25 02:50:51.9264564 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (49, 'team-assistant-calls', '2026-12-25 02:50:51.9274584 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (50, 'team-canvas-imports', '2026-12-25 02:50:51.9298609 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (51, 'team-canvas-copy-receipts', '2026-12-25 02:50:51.9319522 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (52, 'team-canvas-storyboard-runs', '2026-12-25 02:50:51.9329884 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (53, 'team-upscale-submissions', '2026-12-25 02:50:51.9350917 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (54, 'team-transcription-submissions', '2026-12-25 02:50:51.937719 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (55, 'team-art-critique-runs', '2026-12-25 02:50:51.9408759 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (56, 'team-skill-grants', '2026-12-25 02:50:51.9418815 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (57, 'team-media-skill-proof', '2026-12-25 02:50:51.9433881 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (58, 'team-media-character-proof', '2026-12-25 02:50:51.9459022 +0000 UTC');
INSERT INTO local_schema_migrations (version, name, applied_at) VALUES (59, 'team-point-ledger-links', '2026-12-25 02:50:51.9479107 +0000 UTC');
