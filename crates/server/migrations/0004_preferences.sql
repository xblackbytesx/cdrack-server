-- Per-person look (decision 18): follow the system, or always dark or light.
ALTER TABLE users ADD COLUMN theme text NOT NULL DEFAULT 'system' CHECK (theme IN ('system', 'dark', 'light'));
