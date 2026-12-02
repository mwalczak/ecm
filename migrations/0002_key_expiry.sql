-- Keys can expire: web sign-in keys (sign-in with Google) last 30 days; keys for agents don't expire.
ALTER TABLE api_keys ADD COLUMN expires_at timestamptz;
