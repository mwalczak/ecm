-- The language of the web app's interface, chosen by each user.
ALTER TABLE users ADD COLUMN ui_language text NOT NULL DEFAULT 'en' CHECK (ui_language IN ('en', 'pl'));
