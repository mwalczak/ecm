-- The agent key, encrypted with the server's KEY_SECRET, so the app can show it again (other keys are only hashed).
ALTER TABLE api_keys ADD COLUMN sealed bytea;
