CREATE TABLE twin_pages (
    project_id UUID PRIMARY KEY REFERENCES projects(id) ON DELETE CASCADE,
    address TEXT NOT NULL UNIQUE,
    content JSONB,
    published_by TEXT NOT NULL,
    published_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
