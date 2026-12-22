-- Sprints imported from Jira remember their source, so a repeated import updates them.
ALTER TABLE sprints
    ADD COLUMN external_id VARCHAR(128),
    ADD COLUMN external_source TEXT
        CHECK (external_source IS NULL OR octet_length(external_source) BETWEEN 1 AND 1024),
    ADD CONSTRAINT sprint_external_pair CHECK ((external_id IS NULL) = (external_source IS NULL));

CREATE UNIQUE INDEX idx_sprints_project_external_id
    ON sprints (project_id, external_source, external_id)
    WHERE external_id IS NOT NULL;
