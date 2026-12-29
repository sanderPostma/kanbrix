import type {
    Comment,
    CreatedResolvedDay,
    IntakeForm,
    Issue,
    IssueInteractions,
    IssueTemplate,
    Label,
    Notification,
    Project,
    ProjectComponent,
    PublicIntakeForm,
    Release,
    ReleaseNotes,
    Sprint,
    SprintVelocity,
    TicketTime,
} from "../types";

import type { Values } from "../types/configuration";
import { authApi, oauthApi } from "./api/auth";
import { request } from "./api/client";
import { githubApi } from "./api/github";
import { systemBackupsApi } from "./api/systemBackups";
import { automationsApi, configurationApi, webhooksApi, workspacesApi } from "./api/workspaces";

export { ApiError, isPublicAuthEndpoint, notifyUnauthorized, onUnauthorized, request } from "./api/client";
export type {
  AutomationAction,
  AutomationRule,
  AutomationTrigger,
  WebhookDestination,
} from "./api/workspaces";
export type { BackupRecord, BackupSettingsResponse } from "./api/systemBackups";
export type {
  GitHubConnection, GitHubConnectOptions, GitHubConnections, GitHubHistory, GitHubRepository, GitHubSync, GitHubToken,
  GitHubWebhook,
} from "./api/github";

/** Issues per page when a request names no limit; matches DEFAULT_ISSUE_PAGE in the API. */
const ISSUE_PAGE_SIZE = 500;

export const api = {
  configuration: configurationApi,
  auth: authApi,
  oauth: oauthApi,
  workspaces: workspacesApi,
  webhooks: webhooksApi,
  github: githubApi,
  automations: automationsApi,

  // Projects
  projects: {
    list: (workspaceId: string) =>
      request<Project[]>(`/workspaces/${workspaceId}/projects`),
    create: (workspaceId: string, body: { name: string; project_key: string; template?:string; description?: string; theme_color?: string | null; is_private?: boolean }) =>
      request<Project>(`/workspaces/${workspaceId}/projects`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    get: (projectId: string) => request<Project>(`/projects/${projectId}`),
    update: (projectId: string, body: { name?: string; description?: string; theme_color?: string | null; is_private?: boolean }) =>
      request<Project>(`/projects/${projectId}`, {
        method: "PATCH",
        body: JSON.stringify(body),
      }),
    delete: (projectId: string) =>
      request<void>(`/projects/${projectId}`, {
        method: "DELETE",
      }),
    roadmap: {
      get: (projectId: string) =>
        request<import("../types").ProjectRoadmapSettings>(`/projects/${projectId}/roadmap`),
      update: (
        projectId: string,
        body: {
          roadmap_enabled?: boolean;
          roadmap_slug?: string;
          roadmap_title?: string;
          roadmap_description?: string;
        },
      ) =>
        request<import("../types").ProjectRoadmapSettings>(`/projects/${projectId}/roadmap`, {
          method: "PATCH",
          body: JSON.stringify(body),
        }),
    },
    members: {
      list: (projectId: string) =>
        request<
          Array<{
            user_id: string;
            name: string;
            email: string;
            avatar_url?: string | null;
            role: string;
          }>
        >(`/projects/${projectId}/members`),
      upsert: (projectId: string, body: { user_id: string; role?: "Admin" | "Member" }) =>
        request<{
          user_id: string;
          name: string;
          email: string;
          avatar_url?: string | null;
          role: string;
        }>(`/projects/${projectId}/members`, {
          method: "POST",
          body: JSON.stringify(body),
        }),
      remove: (projectId: string, userId: string) =>
        request<void>(`/projects/${projectId}/members/${userId}`, {
          method: "DELETE",
        }),
    },
    sla: {
      list: (projectId: string) =>
        request<
          Array<{
            id: string;
            project_id: string;
            priority: string;
            first_response_minutes: number;
            resolution_minutes: number;
            enabled: boolean;
            updated_at: string;
          }>
        >(`/projects/${projectId}/sla`),
      save: (
        projectId: string,
        policies: Array<{
          priority: string;
          first_response_minutes: number;
          resolution_minutes: number;
          enabled: boolean;
        }>,
      ) =>
        request<
          Array<{
            id: string;
            project_id: string;
            priority: string;
            first_response_minutes: number;
            resolution_minutes: number;
            enabled: boolean;
            updated_at: string;
          }>
        >(`/projects/${projectId}/sla`, {
          method: "PUT",
          body: JSON.stringify({ policies }),
        }),
      summary: (projectId: string) =>
        request<{
          total_tracked: number;
          on_track: number;
          at_risk: number;
          breached: number;
          compliance_percent: number;
          items: Array<{
            issue_id: string;
            identifier: string;
            title: string;
            priority: string;
            target_minutes: number;
            elapsed_minutes: number;
            remaining_minutes: number;
            state: "on_track" | "at_risk" | "breached";
          }>;
        }>(`/projects/${projectId}/sla/summary`),
    },
    recurring: {
      list: (projectId: string) =>
        request<
          Array<{
            id: string;
            project_id: string;
            status_id: string;
            title: string;
            description?: string | null;
            issue_type: string;
            priority: string;
            assignee_id?: string | null;
            cadence: "daily" | "weekly" | "monthly";
            next_run_at: string;
            last_run_at?: string | null;
            enabled: boolean;
            created_at: string;
          }>
        >(`/projects/${projectId}/recurring`),
      create: (
        projectId: string,
        body: {
          title: string;
          description?: string;
          issue_type?: string;
          priority?: string;
          status_id: string;
          assignee_id?: string;
          cadence: "daily" | "weekly" | "monthly";
        },
      ) =>
        request<{ id: string }>(`/projects/${projectId}/recurring`, {
          method: "POST",
          body: JSON.stringify(body),
        }),
      update: (
        projectId: string,
        ruleId: string,
        body: { enabled?: boolean; cadence?: "daily" | "weekly" | "monthly"; title?: string },
      ) =>
        request<{ id: string }>(`/projects/${projectId}/recurring/${ruleId}`, {
          method: "PATCH",
          body: JSON.stringify(body),
        }),
      delete: (projectId: string, ruleId: string) =>
        request<void>(`/projects/${projectId}/recurring/${ruleId}`, {
          method: "DELETE",
        }),
      runNow: (projectId: string, ruleId: string) =>
        request<{ issue_id: string; identifier: string; next_run_at: string }>(
          `/projects/${projectId}/recurring/${ruleId}/run`,
          { method: "POST" },
        ),
    },
    inboundEmail: {
      get: (projectId: string) =>
        request<{
          project_id: string;
          inbound_email_enabled: boolean;
          inbound_email_token?: string | null;
        }>(`/projects/${projectId}/inbound-email`),
      update: (
        projectId: string,
        body: { inbound_email_enabled?: boolean; regenerate_token?: boolean },
      ) =>
        request<{
          project_id: string;
          inbound_email_enabled: boolean;
          inbound_email_token?: string | null;
        }>(`/projects/${projectId}/inbound-email`, {
          method: "PATCH",
          body: JSON.stringify(body),
        }),
    },
    filters: {
      list: (projectId: string) =>
        request<import("../types").SavedFilter[]>(`/projects/${projectId}/filters`),
      create: (projectId: string, body: { name: string; query_params: Record<string, string> }) =>
        request<import("../types").SavedFilter>(`/projects/${projectId}/filters`, {
          method: "POST",
          body: JSON.stringify(body),
        }),
      update: (
        projectId: string,
        filterId: string,
        body: { name: string; query_params: Record<string, string> },
      ) =>
        request<import("../types").SavedFilter>(`/projects/${projectId}/filters/${filterId}`, {
          method: "PATCH",
          body: JSON.stringify(body),
        }),
      delete: (projectId: string, filterId: string) =>
        request<void>(`/projects/${projectId}/filters/${filterId}`, {
          method: "DELETE",
        }),
    },
    boards: {
      list: (projectId: string) =>
        request<import("../types").ProjectBoard[]>(`/projects/${projectId}/boards`),
      create: (
        projectId: string,
        body: {
          name: string;
          description?: string;
          filter_params?: Record<string, string>;
          position?: number;
          is_default?: boolean;
        },
      ) =>
        request<import("../types").ProjectBoard>(`/projects/${projectId}/boards`, {
          method: "POST",
          body: JSON.stringify(body),
        }),
      update: (
        projectId: string,
        boardId: string,
        body: {
          name?: string;
          description?: string | null;
          filter_params?: Record<string, string>;
          position?: number;
          is_default?: boolean;
        },
      ) =>
        request<import("../types").ProjectBoard>(`/projects/${projectId}/boards/${boardId}`, {
          method: "PATCH",
          body: JSON.stringify(body),
        }),
      delete: (projectId: string, boardId: string) =>
        request<void>(`/projects/${projectId}/boards/${boardId}`, {
          method: "DELETE",
        }),
    },
    docs: {
      list: (projectId: string) =>
        request<import("../types").ProjectDoc[]>(`/projects/${projectId}/docs`),
      create: (
        projectId: string,
        body: { title: string; content?: string; parent_id?: string | null },
      ) =>
        request<import("../types").ProjectDoc>(`/projects/${projectId}/docs`, {
          method: "POST",
          body: JSON.stringify(body),
        }),
      update: (
        projectId: string,
        docId: string,
        body: {
          title?: string;
          content?: string;
          parent_id?: string | null;
          expected_updated_at?: string;
        },
      ) =>
        request<import("../types").ProjectDoc>(`/projects/${projectId}/docs/${docId}`, {
          method: "PATCH",
          body: JSON.stringify(body),
        }),
      delete: (projectId: string, docId: string) =>
        request<void>(`/projects/${projectId}/docs/${docId}`, {
          method: "DELETE",
        }),
      move: (projectId: string, docId: string, body: { target_project_id: string }) =>
        request<import("../types").ProjectDoc>(`/projects/${projectId}/docs/${docId}/move`, {
          method: "POST",
          body: JSON.stringify(body),
        }),
      versions: (projectId: string, docId: string) =>
        request<import("../types").ProjectDocVersion[]>(
          `/projects/${projectId}/docs/${docId}/versions`,
        ),
      restoreVersion: (projectId: string, docId: string, versionId: string) =>
        request<import("../types").ProjectDoc>(
          `/projects/${projectId}/docs/${docId}/versions/${versionId}/restore`,
          { method: "POST" },
        ),
      updateShare: (
        projectId: string,
        docId: string,
        body: {
          share_enabled?: boolean;
          share_access?: import("../types").DocShareAccess;
          regenerate_token?: boolean;
        },
      ) =>
        request<import("../types").ProjectDoc>(`/projects/${projectId}/docs/${docId}/share`, {
          method: "PATCH",
          body: JSON.stringify(body),
        }),
      comments: {
        list: (projectId: string, docId: string) =>
          request<import("../types").ProjectDocComment[]>(
            `/projects/${projectId}/docs/${docId}/comments`,
          ),
        create: (projectId: string, docId: string, body: { body: string; quote?: string | null }) =>
          request<import("../types").ProjectDocComment>(
            `/projects/${projectId}/docs/${docId}/comments`,
            {
              method: "POST",
              body: JSON.stringify(body),
            },
          ),
        update: (
          projectId: string,
          docId: string,
          commentId: string,
          body: { resolved?: boolean; body?: string },
        ) =>
          request<import("../types").ProjectDocComment>(
            `/projects/${projectId}/docs/${docId}/comments/${commentId}`,
            {
              method: "PATCH",
              body: JSON.stringify(body),
            },
          ),
        delete: (projectId: string, docId: string, commentId: string) =>
          request<void>(`/projects/${projectId}/docs/${docId}/comments/${commentId}`, {
            method: "DELETE",
          }),
      },
    },
  },

  publicDocs: {
    get: (token: string) =>
      request<import("../types").PublicSharedDoc>(`/public/docs/${encodeURIComponent(token)}`),
    update: (
      token: string,
      body: {
        title?: string;
        content?: string;
        author_name: string;
        expected_updated_at?: string;
      },
    ) =>
      request<import("../types").PublicSharedDoc>(`/public/docs/${encodeURIComponent(token)}`, {
        method: "PATCH",
        body: JSON.stringify(body),
      }),
    createComment: (
      token: string,
      body: { author_name: string; body: string; quote?: string | null },
    ) =>
      request<import("../types").ProjectDocComment>(
        `/public/docs/${encodeURIComponent(token)}/comments`,
        {
          method: "POST",
          body: JSON.stringify(body),
        },
      ),
  },

  publicRoadmap: {
    get: (slug: string, voterKey?: string) => {
      const qs = voterKey ? `?voter_key=${encodeURIComponent(voterKey)}` : "";
      return request<import("../types").PublicRoadmapResponse>(
        `/public/roadmap/${encodeURIComponent(slug)}${qs}`,
      );
    },
    toggleVote: (slug: string, issueId: string, voterKey: string) =>
      request<{ issue_id: string; vote_count: number; voted: boolean }>(
        `/public/roadmap/${encodeURIComponent(slug)}/issues/${issueId}/vote`,
        {
          method: "POST",
          body: JSON.stringify({ voter_key: voterKey }),
        },
      ),
  },

  // Issues
  issues: {
    time: (issueId: string) => request<TicketTime>(`/issues/${issueId}/time`),
    setTimeEstimate: (issueId: string, minutes: number | null) =>
      request<TicketTime>(`/issues/${issueId}/time/estimate`, {
        method: "PUT", body: JSON.stringify(minutes),
      }),
    changeTimer: (issueId: string, action: "start" | "stop") =>
      request<TicketTime>(`/issues/${issueId}/time/${action}`, { method: "POST" }),
    automation: (issueId: string) => request<{
      id: number;
      event: string;
      status: "feed" | "delivered" | "failed" | "pending";
      created_at: string;
    }[]>(`/issues/${issueId}/automation`),
    deadlines: (projectId: string, today: string, onlyMine: boolean) => {
      const params = new URLSearchParams({ today, only_mine: String(onlyMine) });
      return request<{
        items: Pick<Issue, "id" | "identifier" | "title" | "due_date">[];
        overdue_count: number;
      }>(`/projects/${projectId}/deadlines?${params}`);
    },
    counts: (projectId: string, sprint?: string) =>
      request<{ total: number; assigned: number; in_progress: number; completed: number; workload: {id: string | null; name: string; count: number; points: number; unestimated: number}[] }>(`/projects/${projectId}/issue-counts${sprint ? `?sprint_id=${encodeURIComponent(sprint)}` : ""}`),
    list: (
      projectId: string,
      filters: {
        status_id?: string;
        board_id?: string;
        assignee_id?: string;
        type?: string;
        priority?: string;
        sprint_id?: string;
        active_sprint?: boolean;
        exclude_completed_sprints?: boolean;
        search?: string;
        limit?: number;
        offset?: number;
        field_id?:string;field_value?:string;
        recently_updated?: boolean;
        due_before?: string;
        unassigned?: boolean;
        open_only?: boolean;
        flagged?: boolean;
        label_id?: string;
        label_ids?: string[];
      } = {},
      signal?: AbortSignal,
    ) => {
      const params = new URLSearchParams();
      Object.entries(filters).forEach(([k, v]) => {
        if (v !== undefined && v !== "") {
          if (Array.isArray(v)) {
            v.forEach(item => { params.append(k, String(item)); });
          } else {
            params.append(k, String(v));
          }
        }
      });
      const qs = params.toString();
      return request<Issue[]>(`/projects/${projectId}/issues${qs ? `?${qs}` : ""}`, { signal });
    },
    /** Every issue the planning page shows, page by page: those not in a completed sprint. */
    listOpenSprints: async (projectId: string, signal?: AbortSignal): Promise<Issue[]> => {
      // An issue that moves while the pages load can appear twice.
      const issues = new Map<string, Issue>();
      for (let offset = 0; ; offset += ISSUE_PAGE_SIZE) {
        // No limit: the API caps a requested limit at 101.
        const page = await api.issues.list(projectId, { exclude_completed_sprints: true, offset }, signal);
        for (const issue of page) issues.set(issue.id, issue);
        if (page.length < ISSUE_PAGE_SIZE) return [...issues.values()];
      }
    },
    create: (
      projectId: string,
      body: {
        title: string;
        description?: string;
        type?: string;
        priority?: string;
        status_id: string;
        board_id?: string | null;
        assignee_id?: string | null;
        assignee_ids?: string[];
        parent_issue_id?: string | null;
        sprint_id?: string | null;
        release_id?: string | null;
        component_id?: string | null;
        resolution?: string | null;
        start_date?: string | null;
        security_level?: "workspace" | "members" | "admins";
        flagged?: boolean;
        flag_reason?: string | null;
        story_points?: number | null;
        custom_values?: Values;
        before_issue_id?: string;
        due_date?: string | null;
        labels?: string[];
        subtasks?: Array<{
          title: string;
          type?: string;
          priority?: string;
          custom_values?: Values;
        }>;
        links?: Array<{
          target_identifier: string;
          link_type: string;
        }>;
      }
    ) =>
      request<Issue>(`/projects/${projectId}/issues`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    get: (issueId: string) => request<Issue>(`/issues/${issueId}`),
    update: (
      issueId: string,
      body: {
        title?: string;
        description?: string;
        type?: string;
        priority?: string;
        status_id?: string;
        board_id?: string | null;
        assignee_id?: string | null;
        assignee_ids?: string[];
        parent_issue_id?: string | null;
        sprint_id?: string | null;
        release_id?: string | null;
        component_id?: string | null;
        resolution?: string | null;
        start_date?: string | null;
        security_level?: "workspace" | "members" | "admins";
        flagged?: boolean;
        flag_reason?: string | null;
        story_points?: number | null;
        custom_values?: Values;
        due_date?: string | null;
        labels?: string[];
      }
    ) =>
      request<Issue>(`/issues/${issueId}`, {
        method: "PATCH",
        body: JSON.stringify(body),
      }),
    interactions: (issueId: string) =>
      request<IssueInteractions>(`/issues/${issueId}/interactions`),
    watch: (issueId: string) =>
      request<void>(`/issues/${issueId}/watch`, { method: "POST" }),
    unwatch: (issueId: string) =>
      request<void>(`/issues/${issueId}/watch`, { method: "DELETE" }),
    vote: (issueId: string) =>
      request<void>(`/issues/${issueId}/vote`, { method: "POST" }),
    unvote: (issueId: string) =>
      request<void>(`/issues/${issueId}/vote`, { method: "DELETE" }),
    clone: (issueId: string, body: { title?: string; include_subtasks?: boolean } = {}) =>
      request<{ id: string; project_id: string; identifier: string }>(`/issues/${issueId}/clone`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    move: (issueId: string, body: { target_project_id: string; target_status_id: string }) =>
      request<{ id: string; project_id: string; identifier: string }>(`/issues/${issueId}/move`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    reorder: (issueId: string, body: { status_id: string; position: number }) =>
      request<void>(`/issues/${issueId}/reorder`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    delete: (issueId: string) => request<void>(`/issues/${issueId}`, { method: "DELETE" }),
    relations: (issueId: string) =>
      request<import("../types").IssueRelations>(`/issues/${issueId}/relations`),
    addLink: (issueId: string, body: { target_identifier: string; link_type: string }) =>
      request<void>(`/issues/${issueId}/links`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    removeLink: (issueId: string, linkId: string) =>
      request<void>(`/issues/${issueId}/links/${linkId}`, {
        method: "DELETE",
      }),
    removeSubtask: (issueId: string, subtaskId: string) =>
      request<void>(`/issues/${issueId}/subtasks/${subtaskId}`, {
        method: "DELETE",
      }),
    bulkUpdate: (
      projectId: string,
      body: {
        issue_ids: string[];
        status_id?: string;
        priority?: string;
        assignee_id?: string | null;
        sprint_id?: string | null;
        release_id?: string | null;
        board_id?: string | null;
        add_label_ids?: string[];
        remove_label_ids?: string[];
        archive?: boolean;
      },
    ) =>
      request<{ updated_count: number }>(`/projects/${projectId}/issues/bulk`, {
        method: "PATCH",
        body: JSON.stringify(body),
      }),
  },

  // Releases
  releases: {
    list: (projectId: string) => request<Release[]>(`/projects/${projectId}/releases`),
    create: (
      projectId: string,
      body: { name: string; description?: string; start_date?: string; release_date?: string },
    ) =>
      request<Release>(`/projects/${projectId}/releases`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    update: (
      projectId: string,
      releaseId: string,
      body: { name?: string; description?: string; status?: string; start_date?: string; release_date?: string },
    ) =>
      request<Release>(`/projects/${projectId}/releases/${releaseId}`, {
        method: "PATCH",
        body: JSON.stringify(body),
      }),
    delete: (projectId: string, releaseId: string) =>
      request<void>(`/projects/${projectId}/releases/${releaseId}`, { method: "DELETE" }),
    notes: (projectId: string, releaseId: string) =>
      request<ReleaseNotes>(`/projects/${projectId}/releases/${releaseId}/notes`),
  },

  // Issue Templates
  templates: {
    list: (projectId: string) => request<IssueTemplate[]>(`/projects/${projectId}/templates`),
    create: (
      projectId: string,
      body: {
        name: string;
        description?: string;
        issue_type?: string;
        priority?: string;
        default_title?: string;
        default_description?: string;
      },
    ) =>
      request<IssueTemplate>(`/projects/${projectId}/templates`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    update: (
      projectId: string,
      templateId: string,
      body: {
        name?: string;
        description?: string;
        issue_type?: string;
        priority?: string;
        default_title?: string;
        default_description?: string;
      },
    ) =>
      request<IssueTemplate>(`/projects/${projectId}/templates/${templateId}`, {
        method: "PATCH",
        body: JSON.stringify(body),
      }),
    delete: (projectId: string, templateId: string) =>
      request<void>(`/projects/${projectId}/templates/${templateId}`, { method: "DELETE" }),
  },

  // Components
  components: {
    list: (projectId: string) => request<ProjectComponent[]>(`/projects/${projectId}/components`),
    create: (
      projectId: string,
      body: { name: string; description?: string; lead_user_id?: string | null },
    ) =>
      request<ProjectComponent>(`/projects/${projectId}/components`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    update: (
      projectId: string,
      componentId: string,
      body: { name?: string; description?: string | null; lead_user_id?: string | null },
    ) =>
      request<ProjectComponent>(`/projects/${projectId}/components/${componentId}`, {
        method: "PATCH",
        body: JSON.stringify(body),
      }),
    delete: (projectId: string, componentId: string) =>
      request<void>(`/projects/${projectId}/components/${componentId}`, { method: "DELETE" }),
  },

  // Intake Forms
  forms: {
    list: (projectId: string) => request<IntakeForm[]>(`/projects/${projectId}/forms`),
    create: (
      projectId: string,
      body: {
        title: string;
        description?: string;
        default_status_id?: string | null;
        default_type?: string;
        default_priority?: string;
        is_public?: boolean;
        enabled?: boolean;
      },
    ) =>
      request<IntakeForm>(`/projects/${projectId}/forms`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    update: (
      projectId: string,
      formId: string,
      body: {
        title?: string;
        description?: string | null;
        default_status_id?: string | null;
        default_type?: string;
        default_priority?: string;
        is_public?: boolean;
        enabled?: boolean;
      },
    ) =>
      request<IntakeForm>(`/projects/${projectId}/forms/${formId}`, {
        method: "PATCH",
        body: JSON.stringify(body),
      }),
    delete: (projectId: string, formId: string) =>
      request<void>(`/projects/${projectId}/forms/${formId}`, { method: "DELETE" }),
    getPublic: (slug: string) => request<PublicIntakeForm>(`/forms/${encodeURIComponent(slug)}`),
    submitPublic: (
      slug: string,
      body: {
        title: string;
        description?: string;
        reporter_name?: string;
        reporter_email?: string;
        priority?: string;
        type?: string;
      },
    ) =>
      request<{ identifier: string; issue_id: string }>(`/forms/${encodeURIComponent(slug)}/submit`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
  },

  // Reports
  reports: {
    velocity: (projectId: string) => request<SprintVelocity[]>(`/projects/${projectId}/reports/velocity`),
    createdVsResolved: (projectId: string) =>
      request<CreatedResolvedDay[]>(`/projects/${projectId}/reports/created-vs-resolved`),
  },

  // Comments
  comments: {
    list: (issueId: string) => request<Comment[]>(`/issues/${issueId}/comments`),
    create: (issueId: string, body: { body: string }) =>
      request<Comment>(`/issues/${issueId}/comments`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    update: (issueId: string, commentId: string, body: { body: string }) =>
      request<Comment>(`/issues/${issueId}/comments/${commentId}`, {
        method: "PATCH",
        body: JSON.stringify(body),
      }),
    delete: (issueId: string, commentId: string) =>
      request<void>(`/issues/${issueId}/comments/${commentId}`, {
        method: "DELETE",
      }),
  },

  // Sprints
  sprints: {
    list: (projectId: string) => request<Sprint[]>(`/projects/${projectId}/sprints`),
    create: (
      projectId: string,
      body: { name: string; goal?: string; start_date?: string; end_date?: string }
    ) =>
      request<Sprint>(`/projects/${projectId}/sprints`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    start: (sprintId: string) =>
      request<void>(`/sprints/${sprintId}/start`, { method: "POST" }),
    complete: (
      sprintId: string,
      body?: {
        move_incomplete_to?: "backlog" | "next_sprint" | "new_sprint";
        target_sprint_id?: string;
        new_sprint_name?: string;
      },
    ) =>
      request<void>(`/sprints/${sprintId}/complete`, {
        method: "POST",
        ...(body ? { body: JSON.stringify(body) } : {}),
      }),
  },

  // Notifications
  notifications: {
    list: () => request<Notification[]>("/notifications"),
    markRead: (id: string) =>
      request<void>(`/notifications/${id}/read`, { method: "POST" }),
  },

  // Labels
  labels: {
    list: (workspaceId: string, projectId?: string) =>
      request<Label[]>(
        projectId
          ? `/workspaces/${workspaceId}/labels?project_id=${encodeURIComponent(projectId)}`
          : `/workspaces/${workspaceId}/labels`,
      ),
    create: (workspaceId: string, body: { name: string; color?: string; project_id?: string }) =>
      request<Label>(`/workspaces/${workspaceId}/labels`, {
        method: "POST",
        body: JSON.stringify(body),
      }),
    delete: (labelId: string) =>
      request<void>(`/labels/${labelId}`, { method: "DELETE" }),
  },

  // Issue Labels
  issueLabels: {
    list: (issueId: string) =>
      request<Label[]>(`/issues/${issueId}/labels`),
    set: (issueId: string, labelIds: string[]) =>
      request<void>(`/issues/${issueId}/labels`, {
        method: "POST",
        body: JSON.stringify(labelIds),
      }),
  },

  // AI Bot
  aiBot: {
    get: (workspaceId: string) =>
      request<import("../types").AiBotSettings>(`/workspaces/${workspaceId}/ai-bot`),
    status: (workspaceId: string) =>
      request<import("../types").AiBotStatus>(`/workspaces/${workspaceId}/ai-bot/status`),
    save: (
      workspaceId: string,
      body: {
        enabled: boolean;
        provider: import("../types").AiBotProvider;
        bot_name: string;
        bot_handle: string;
        api_base_url: string;
        model: string;
        api_key?: string;
        clear_api_key?: boolean;
        system_prompt?: string;
        auto_reply_mentions: boolean;
      },
    ) =>
      request<import("../types").AiBotSettings>(`/workspaces/${workspaceId}/ai-bot`, {
        method: "PUT",
        body: JSON.stringify(body),
      }),
    test: (workspaceId: string) =>
      request<import("../types").AiBotTestResult>(`/workspaces/${workspaceId}/ai-bot/test`, {
        method: "POST",
      }),
    assistIssue: (
      workspaceId: string,
      issueId: string,
      body: {
        action: "summarize" | "triage" | "suggest_reply" | "break_down" | "ask";
        prompt?: string;
        post_comment?: boolean;
      },
    ) =>
      request<import("../types").AiBotAssistResponse>(
        `/workspaces/${workspaceId}/ai-bot/issues/${issueId}/assist`,
        {
          method: "POST",
          body: JSON.stringify(body),
        },
      ),
    draftReleaseNotes: (
      workspaceId: string,
      body: {
        project_id: string;
        release_name?: string;
        issue_ids: string[];
      },
    ) =>
      request<{ bot_name: string; model: string; content: string }>(
        `/workspaces/${workspaceId}/ai-bot/draft-release-notes`,
        {
          method: "POST",
          body: JSON.stringify(body),
        },
      ),
  },

  portfolio: {
    get: (workspaceId: string) =>
      request<{
        total_projects: number;
        total_open: number;
        total_in_progress: number;
        total_done: number;
        total_overdue: number;
        projects: Array<{
          project_id: string;
          project_key: string;
          name: string;
          is_private: boolean;
          total_issues: number;
          todo_issues: number;
          in_progress_issues: number;
          done_issues: number;
          overdue_issues: number;
        }>;
        workload: Array<{
          user_id?: string | null;
          name: string;
          open_issues: number;
          overdue_issues: number;
        }>;
        upcoming_releases: Array<{
          id: string;
          project_id: string;
          project_key: string;
          project_name: string;
          name: string;
          status: string;
          release_date?: string | null;
          issue_count: number;
        }>;
      }>(`/workspaces/${workspaceId}/portfolio`),
  },

  systemBackups: systemBackupsApi,
};
