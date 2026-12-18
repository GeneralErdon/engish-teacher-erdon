-- The settings database as the Python api's migrations leave it at revision 0005, with the same
-- tables, columns (in the same order), defaults and named constraints. Later changes go in new
-- files; rusqlite_migration records the version in `PRAGMA user_version`.

CREATE TABLE llm_providers (
	id VARCHAR(40) NOT NULL,
	position INTEGER NOT NULL,
	name VARCHAR(60) NOT NULL,
	kind VARCHAR(40) NOT NULL,
	base_url VARCHAR(2048) NOT NULL,
	api_key BLOB,
	updated_at DATETIME DEFAULT CURRENT_TIMESTAMP NOT NULL,
	CONSTRAINT pk_llm_providers PRIMARY KEY (id)
);

-- No foreign key: a task may use the environment's provider, which has no row.
CREATE TABLE llm_tasks (
	task VARCHAR(20) NOT NULL,
	provider_id VARCHAR(40) NOT NULL,
	model VARCHAR(200) NOT NULL,
	updated_at DATETIME DEFAULT CURRENT_TIMESTAMP NOT NULL,
	CONSTRAINT pk_llm_tasks PRIMARY KEY (task)
);

CREATE TABLE learner_profile (
	id INTEGER NOT NULL,
	level VARCHAR(2) NOT NULL,
	explanations VARCHAR(10) NOT NULL,
	updated_at DATETIME DEFAULT CURRENT_TIMESTAMP NOT NULL,
	CONSTRAINT pk_learner_profile PRIMARY KEY (id),
	CONSTRAINT ck_learner_profile_single_row CHECK (id = 1)
);

-- `stt_engine` and `stt_gpu_model` come after `updated_at`, where Python's 0003 added them.
CREATE TABLE speech_settings (
	id INTEGER NOT NULL,
	stt_model VARCHAR(200) NOT NULL,
	tts_model VARCHAR(200) NOT NULL,
	tts_voice VARCHAR(100) NOT NULL,
	tts_speed FLOAT NOT NULL,
	max_turn_s INTEGER NOT NULL,
	updated_at DATETIME DEFAULT CURRENT_TIMESTAMP NOT NULL,
	stt_engine VARCHAR(20) DEFAULT 'openai' NOT NULL,
	stt_gpu_model VARCHAR(200) DEFAULT '' NOT NULL,
	CONSTRAINT pk_speech_settings PRIMARY KEY (id),
	CONSTRAINT ck_speech_settings_single_row CHECK (id = 1)
);

CREATE TABLE notebook_settings (
	id INTEGER NOT NULL,
	folder VARCHAR(1024),
	auto_material BOOLEAN DEFAULT 0 NOT NULL,
	updated_at DATETIME DEFAULT CURRENT_TIMESTAMP NOT NULL,
	CONSTRAINT pk_notebook_settings PRIMARY KEY (id),
	CONSTRAINT ck_notebook_settings_single_row CHECK (id = 1)
);
