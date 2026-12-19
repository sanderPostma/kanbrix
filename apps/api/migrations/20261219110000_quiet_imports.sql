-- A transaction of an import run sets `kanbrix.import` to `on` (`SET LOCAL`, so it ends with the
-- transaction). While it is on, the issues the run writes queue nothing for webhooks, automations
-- or notifications. The history of the issues and the live updates of open boards are not
-- affected, and neither is anything done outside a run.
--
-- The functions below are the definitions of 20261124000000_configuration.sql and
-- 20261201160000_webhook_destinations_automations.sql with the check at the top.

CREATE OR REPLACE FUNCTION queue_issue_event(issue issues, event_name text, deadline date DEFAULT NULL) RETURNS void LANGUAGE plpgsql AS $$
DECLARE subscription integration_settings; event_id bigint;
BEGIN
    IF current_setting('kanbrix.import', true) = 'on' THEN RETURN; END IF;
    SELECT settings.* INTO subscription FROM integration_settings settings JOIN projects p USING(workspace_id)
        WHERE p.id=issue.project_id AND event_name=ANY(settings.events);
    IF NOT FOUND THEN RETURN; END IF;
    INSERT INTO integration_events(workspace_id,issue_id,event,payload,destination,due_key)
        VALUES(subscription.workspace_id,issue.id,event_name,jsonb_build_object('issue_id',issue.id,'project_id',issue.project_id,'status_id',issue.status_id,'event',event_name,'due_date',issue.due_date),subscription.destination,deadline)
        ON CONFLICT DO NOTHING RETURNING id INTO event_id;
    IF event_id IS NOT NULL AND subscription.notify_assignee AND issue.assignee_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM personal_preferences WHERE user_id=issue.assignee_id AND NOT notify) THEN
        INSERT INTO notifications(recipient_id,type,payload) VALUES(issue.assignee_id,event_name,jsonb_build_object('issue_id',issue.id,'message',issue.title));
    END IF;
END;
$$;

CREATE OR REPLACE FUNCTION queue_automation_event() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE ws uuid; ev text; prev_status uuid; cur_depth integer;
BEGIN
    IF current_setting('kanbrix.import', true) = 'on' THEN
        RETURN NEW;
    END IF;
    IF TG_OP = 'INSERT' THEN
        ev := 'issue.created';
    ELSIF OLD.status_id IS DISTINCT FROM NEW.status_id THEN
        ev := 'issue.status_changed';
        prev_status := OLD.status_id;
    ELSE
        RETURN NEW;
    END IF;
    SELECT workspace_id INTO ws FROM projects WHERE id = NEW.project_id;
    IF NOT EXISTS (
        SELECT 1 FROM workspace_automation_rules
        WHERE workspace_id = ws AND enabled AND trigger = ev
    ) THEN
        RETURN NEW;
    END IF;
    -- Status moves made by automations carry an increasing depth so rules cannot loop forever.
    cur_depth := COALESCE(NULLIF(current_setting('kanbrix.automation_depth', true), ''), '0')::integer;
    INSERT INTO automation_events(workspace_id, issue_id, trigger, from_status_id, to_status_id, depth)
    VALUES (ws, NEW.id, ev, prev_status, NEW.status_id, cur_depth);
    RETURN NEW;
END;
$$;
