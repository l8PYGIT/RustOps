ALTER TABLE domains ADD COLUMN ssl_mode TEXT NOT NULL DEFAULT 'http';
ALTER TABLE domains ADD COLUMN ssl_cert_path TEXT;
ALTER TABLE domains ADD COLUMN ssl_key_path TEXT;
ALTER TABLE domains ADD COLUMN force_https INTEGER NOT NULL DEFAULT 1;
ALTER TABLE domains ADD COLUMN websocket INTEGER NOT NULL DEFAULT 1;
ALTER TABLE domains ADD COLUMN proxy_buffering INTEGER NOT NULL DEFAULT 0;
ALTER TABLE domains ADD COLUMN client_max_body_size TEXT;
ALTER TABLE domains ADD COLUMN proxy_read_timeout_secs INTEGER NOT NULL DEFAULT 120;
ALTER TABLE domains ADD COLUMN auto_managed INTEGER NOT NULL DEFAULT 0;

UPDATE domains
SET ssl_mode = CASE WHEN ssl_enabled != 0 THEN 'certbot' ELSE 'http' END;

CREATE TABLE IF NOT EXISTS nginx_settings (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    base_domain TEXT,
    auto_subdomain_enabled INTEGER NOT NULL DEFAULT 0,
    default_ssl_mode TEXT NOT NULL DEFAULT 'http',
    default_ssl_cert_path TEXT,
    default_ssl_key_path TEXT,
    default_force_https INTEGER NOT NULL DEFAULT 1,
    default_websocket INTEGER NOT NULL DEFAULT 1,
    default_proxy_buffering INTEGER NOT NULL DEFAULT 0,
    default_client_max_body_size TEXT DEFAULT '20m',
    default_proxy_read_timeout_secs INTEGER NOT NULL DEFAULT 120,
    certbot_email TEXT,
    updated_at TEXT NOT NULL DEFAULT ''
);

INSERT OR IGNORE INTO nginx_settings (id, updated_at) VALUES (1, '');
