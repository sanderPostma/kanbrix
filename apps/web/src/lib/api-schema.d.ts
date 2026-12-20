// Generated from the Kanbrix API contract. Run npm run generate:api to refresh.
export interface paths {
    "/api/v1/auth/avatar": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["upload_user_avatar"];
        delete: operations["remove_user_avatar"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/auth/avatars/{user_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["download_user_avatar"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/auth/login": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["login"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/auth/logout": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["logout"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/auth/me": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["me"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/auth/register": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["register"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/invitations/{invitation_id}/accept": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["accept_invitation"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/invitations/{invitation_id}/decline": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["decline_invitation"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/issues/{issue_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["get_issue"];
        put?: never;
        post?: never;
        delete: operations["delete_issue"];
        options?: never;
        head?: never;
        patch: operations["update_issue"];
        trace?: never;
    };
    "/api/v1/issues/{issue_id}/comments": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list_comments"];
        put?: never;
        post: operations["create_comment"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/issues/{issue_id}/labels": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["get_issue_labels"];
        put?: never;
        post: operations["add_labels_to_issue"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/issues/{issue_id}/reorder": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["reorder_issue"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/issues/{issue}/attachments": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list"];
        put?: never;
        post: operations["upload_issue_attachment"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/issues/{issue}/attachments/{id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["download_issue_attachment"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/labels/{label_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        delete: operations["delete_label"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/notifications": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list_notifications"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/notifications/{notification_id}/read": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["mark_read"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/projects/{project_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["get_project"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch: operations["update_project"];
        trace?: never;
    };
    "/api/v1/projects/{project_id}/deadlines": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list_project_deadlines"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/projects/{project_id}/issue-counts": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["issue_counts"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/projects/{project_id}/issues": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list_project_issues"];
        put?: never;
        post: operations["create_issue"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/projects/{project_id}/sprints": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list_project_sprints"];
        put?: never;
        post: operations["create_sprint"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/projects/{project}/live": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["board"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/projects/{project}/report": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["report"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/sprints/{sprint_id}/complete": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["complete_sprint"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/sprints/{sprint_id}/start": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["start_sprint"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/workspaces": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list_workspaces"];
        put?: never;
        post: operations["create_workspace"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/workspaces/{workspace_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["get_workspace"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch: operations["update_workspace"];
        trace?: never;
    };
    "/api/v1/workspaces/{workspace_id}/activity": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list_workspace_activity"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/workspaces/{workspace_id}/avatar": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["upload_workspace_avatar"];
        delete: operations["remove_workspace_avatar"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/workspaces/{workspace_id}/avatar/file": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["download_workspace_avatar"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/workspaces/{workspace_id}/invitations": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post: operations["invite_member"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/workspaces/{workspace_id}/labels": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list_labels"];
        put?: never;
        post: operations["create_label"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/workspaces/{workspace_id}/members": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list_members"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/workspaces/{workspace_id}/members/{user_id}": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get?: never;
        put?: never;
        post?: never;
        delete: operations["remove_member"];
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/workspaces/{workspace_id}/my-work": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list_workspace_my_work"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/workspaces/{workspace_id}/projects": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["list_workspace_projects"];
        put?: never;
        post: operations["create_project"];
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
    "/api/v1/workspaces/{workspace}/search": {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        get: operations["search"];
        put?: never;
        post?: never;
        delete?: never;
        options?: never;
        head?: never;
        patch?: never;
        trace?: never;
    };
}
export type webhooks = Record<string, never>;
export interface components {
    schemas: {
        ActivityLogResponse: {
            action: string;
            actor_avatar_url?: string | null;
            /** Format: uuid */
            actor_id?: string | null;
            actor_name?: string | null;
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            entity_id: string;
            entity_type: string;
            /** Format: uuid */
            id: string;
            metadata: unknown;
            /** Format: uuid */
            workspace_id: string;
        };
        Attachment: {
            content_type?: string | null;
            filename: string;
            /** Format: uuid */
            id: string;
            /** Format: int64 */
            size: number;
        };
        AuthResponse: {
            /** Format: uuid */
            joined_workspace_id?: string | null;
            user: components["schemas"]["UserResponse"];
        };
        CommentResponse: {
            author_avatar_url?: string | null;
            /** Format: uuid */
            author_id: string;
            author_name: string;
            body: string;
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            id: string;
            /** Format: uuid */
            issue_id: string;
            /** Format: date-time */
            updated_at: string;
        };
        CreateCommentRequest: {
            body: string;
        };
        CreateIssueRequest: {
            /** Format: uuid */
            assignee_id?: string | null;
            /** Format: uuid */
            before_issue_id?: string | null;
            custom_values?: unknown;
            description?: string | null;
            /** Format: date-time */
            due_date?: string | null;
            labels?: string[] | null;
            /** Format: uuid */
            parent_issue_id?: string | null;
            priority?: string | null;
            /** Format: uuid */
            sprint_id?: string | null;
            /** Format: uuid */
            status_id: string;
            /** Format: int32 */
            story_points?: number | null;
            title: string;
            type?: string | null;
        };
        CreateLabelRequest: {
            color?: string | null;
            name: string;
            /** Format: uuid */
            project_id?: string | null;
        };
        CreateProjectRequest: {
            description?: string | null;
            name: string;
            project_key: string;
            template?: string | null;
            /** @description Optional `#RRGGBB` accent for this project. */
            theme_color?: string | null;
        };
        CreateSprintRequest: {
            /** Format: date-time */
            end_date?: string | null;
            goal?: string | null;
            name: string;
            /** Format: date-time */
            start_date?: string | null;
        };
        CreateWorkspaceRequest: {
            name: string;
            slug: string;
        };
        Hit: {
            /** Format: uuid */
            id: string;
            identifier: string;
            /** Format: uuid */
            project_id: string;
            title: string;
        };
        InviteMemberRequest: {
            email: string;
            role: string;
        };
        InviteMemberResponse: {
            email_sent: boolean;
            invitation_link: string;
            notified_existing_user: boolean;
        };
        IssueCounts: {
            /** Format: int64 */
            assigned: number;
            /** Format: int64 */
            completed: number;
            /** Format: int64 */
            in_progress: number;
            /** Format: int64 */
            total: number;
            workload: unknown;
        };
        IssueResponse: {
            assignee_avatar_url?: string | null;
            /** Format: uuid */
            assignee_id?: string | null;
            assignee_name?: string | null;
            /** Format: date-time */
            created_at: string;
            custom_values: unknown;
            description?: string | null;
            /** Format: date-time */
            due_date?: string | null;
            /** Format: uuid */
            id: string;
            identifier: string;
            /** Format: int32 */
            issue_number: number;
            labels: components["schemas"]["Label"][];
            /** Format: uuid */
            parent_issue_id?: string | null;
            /** Format: double */
            position: number;
            priority: string;
            /** Format: uuid */
            project_id: string;
            project_key: string;
            reporter_avatar_url?: string | null;
            /** Format: uuid */
            reporter_id: string;
            reporter_name: string;
            /** Format: uuid */
            sprint_id?: string | null;
            status_category: string;
            /** Format: uuid */
            status_id: string;
            status_name: string;
            /** Format: int32 */
            story_points?: number | null;
            title: string;
            type: string;
            /** Format: date-time */
            updated_at: string;
        };
        Label: {
            color: string;
            /** Format: uuid */
            id: string;
            name: string;
            /** Format: uuid */
            workspace_id: string;
        };
        LoginRequest: {
            email: string;
            invitation_token?: string | null;
            password: string;
        };
        MyWork: {
            items: components["schemas"]["WorkItem"][];
            /** Format: int64 */
            next_offset?: number | null;
        };
        NotificationResponse: {
            /** Format: uuid */
            actor_id?: string | null;
            actor_name?: string | null;
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            id: string;
            payload: unknown;
            /** Format: date-time */
            read_at?: string | null;
            /** Format: uuid */
            recipient_id: string;
            type: string;
        };
        ProjectDeadline: {
            /** Format: date-time */
            due_date: string;
            /** Format: uuid */
            id: string;
            identifier: string;
            title: string;
        };
        ProjectDeadlines: {
            items: components["schemas"]["ProjectDeadline"][];
            /** Format: int64 */
            overdue_count: number;
        };
        ProjectResponse: {
            /** Format: date-time */
            archived_at?: string | null;
            /** Format: date-time */
            created_at: string;
            description?: string | null;
            /** Format: uuid */
            id: string;
            /** Format: int32 */
            issue_counter: number;
            name: string;
            project_key: string;
            statuses?: components["schemas"]["StatusSummary"][] | null;
            theme_color?: string | null;
            /** Format: date-time */
            updated_at: string;
            /** Format: uuid */
            workspace_id: string;
        };
        RegisterRequest: {
            email: string;
            invitation_token?: string | null;
            name: string;
            password: string;
        };
        ReorderIssueRequest: {
            /** Format: double */
            position: number;
            /** Format: uuid */
            status_id: string;
        };
        ReportDay: {
            /** Format: int64 */
            active: number;
            /** Format: int64 */
            backlog: number;
            /** Format: double */
            cycle_days?: number | null;
            day: string;
            /** Format: int64 */
            done: number;
            /** Format: double */
            lead_days?: number | null;
            /** Format: int64 */
            review: number;
            /** Format: int64 */
            todo: number;
        };
        SprintResponse: {
            /** Format: date-time */
            created_at: string;
            /** Format: date-time */
            end_date?: string | null;
            goal?: string | null;
            /** Format: uuid */
            id: string;
            name: string;
            /** Format: uuid */
            project_id: string;
            /** Format: date-time */
            start_date?: string | null;
            status: string;
        };
        StatusSummary: {
            category: string;
            /** Format: uuid */
            id: string;
            name: string;
            /** Format: double */
            position: number;
            /** Format: int32 */
            wip_limit?: number | null;
        };
        UpdateIssueRequest: {
            /** Format: uuid */
            assignee_id?: string | null;
            custom_values?: unknown;
            description?: string | null;
            /** Format: date-time */
            due_date?: string | null;
            labels?: string[] | null;
            /** Format: double */
            position?: number | null;
            priority?: string | null;
            /** Format: uuid */
            sprint_id?: string | null;
            /** Format: uuid */
            status_id?: string | null;
            /** Format: int32 */
            story_points?: number | null;
            title?: string | null;
            type?: string | null;
        };
        UpdateProjectRequest: {
            description?: string | null;
            name?: string | null;
            /** @description Set to a `#RRGGBB` value, or `null` to clear and fall back to workspace branding. */
            theme_color?: string | null;
        };
        UpdateWorkspaceRequest: {
            name?: string | null;
            slug?: string | null;
        };
        UserResponse: {
            avatar_url?: string | null;
            can_manage_instance_backups: boolean;
            /** Format: date-time */
            created_at: string;
            email: string;
            /** Format: uuid */
            id: string;
            name: string;
        };
        WorkItem: {
            /** Format: date-time */
            due_date?: string | null;
            /** Format: uuid */
            id: string;
            identifier: string;
            project_name: string;
            status_name: string;
            title: string;
        };
        WorkspaceMemberResponse: {
            avatar_url?: string | null;
            email: string;
            /** Format: date-time */
            joined_at: string;
            name: string;
            role: string;
            /** Format: uuid */
            user_id: string;
        };
        WorkspaceResponse: {
            avatar_url?: string | null;
            /** Format: date-time */
            created_at: string;
            /** Format: uuid */
            id: string;
            name: string;
            /** Format: uuid */
            owner_id: string;
            role: string;
            slug: string;
            /** Format: date-time */
            updated_at: string;
        };
    };
    responses: never;
    parameters: never;
    requestBodies: never;
    headers: never;
    pathItems: never;
}
export type $defs = Record<string, never>;
export interface operations {
    upload_user_avatar: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        /** @description Image file in the file form field (PNG, JPEG, GIF, or WebP, max 2 MiB) */
        requestBody: {
            content: {
                "multipart/form-data": string;
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["UserResponse"];
                };
            };
        };
    };
    remove_user_avatar: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["UserResponse"];
                };
            };
        };
    };
    download_user_avatar: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description User ID */
                user_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "image/*": unknown;
                };
            };
        };
    };
    login: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["LoginRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AuthResponse"];
                };
            };
        };
    };
    logout: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    me: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["UserResponse"];
                };
            };
        };
    };
    register: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["RegisterRequest"];
            };
        };
        responses: {
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["AuthResponse"];
                };
            };
        };
    };
    accept_invitation: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Invitation id */
                invitation_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceResponse"];
                };
            };
        };
    };
    decline_invitation: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Invitation id */
                invitation_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    get_issue: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description issue id */
                issue_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["IssueResponse"];
                };
            };
        };
    };
    delete_issue: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description issue id */
                issue_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    update_issue: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description issue id */
                issue_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateIssueRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["IssueResponse"];
                };
            };
        };
    };
    list_comments: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description issue id */
                issue_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CommentResponse"][];
                };
            };
        };
    };
    create_comment: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description issue id */
                issue_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateCommentRequest"];
            };
        };
        responses: {
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["CommentResponse"];
                };
            };
        };
    };
    get_issue_labels: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description issue id */
                issue_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Label"][];
                };
            };
        };
    };
    add_labels_to_issue: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description issue id */
                issue_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": string[];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    reorder_issue: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description issue id */
                issue_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["ReorderIssueRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    list: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Issue ID */
                issue: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Attachment"][];
                };
            };
        };
    };
    upload_issue_attachment: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Issue ID */
                issue: string;
            };
            cookie?: never;
        };
        /** @description One binary file in the file form field */
        requestBody: {
            content: {
                "multipart/form-data": string;
            };
        };
        responses: {
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Attachment"];
                };
            };
        };
    };
    download_issue_attachment: {
        parameters: {
            query?: {
                /** @description Serve for in-browser preview when true/1; ignored for HTML/SVG/XML */
                inline?: boolean;
            };
            header?: {
                /** @description A single byte range, such as bytes=0-1023 */
                Range?: string | null;
            };
            path: {
                /** @description Issue ID */
                issue: string;
                /** @description Attachment ID */
                id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/octet-stream": unknown;
                };
            };
            /** @description The requested byte range */
            206: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/octet-stream": unknown;
                };
            };
            /** @description The byte range lies outside the file */
            416: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    delete_label: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description label id */
                label_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    list_notifications: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["NotificationResponse"][];
                };
            };
        };
    };
    mark_read: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description notification id */
                notification_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    get_project: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description project id */
                project_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ProjectResponse"];
                };
            };
        };
    };
    update_project: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description project id */
                project_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateProjectRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ProjectResponse"];
                };
            };
        };
    };
    list_project_deadlines: {
        parameters: {
            query: {
                /** @description Current calendar date. Returns overdue items and items due within the seven-day window starting on this date. */
                today: string;
                /** @description Restrict results to the signed-in user */
                only_mine?: boolean;
            };
            header?: never;
            path: {
                /** @description Project ID */
                project_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ProjectDeadlines"];
                };
            };
        };
    };
    issue_counts: {
        parameters: {
            query?: {
                /** @description Limit workload breakdown to this sprint */
                sprint_id?: string;
            };
            header?: never;
            path: {
                /** @description project id */
                project_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["IssueCounts"];
                };
            };
        };
    };
    list_project_issues: {
        parameters: {
            query?: {
                /** @description field id */
                field_id?: string;
                /** @description field value */
                field_value?: string;
                /** @description status id */
                status_id?: string;
                /** @description assignee id */
                assignee_id?: string;
                /** @description type */
                type?: string;
                /** @description priority */
                priority?: string;
                /** @description sprint id */
                sprint_id?: string;
                /** @description Only issues in a running sprint */
                active_sprint?: boolean;
                /** @description Leave out issues in a completed sprint */
                exclude_completed_sprints?: boolean;
                /** @description filter by label id */
                label_id?: string;
                /** @description comma-separated label ids (issues having ALL specified labels) */
                label_ids?: string;
                /** @description search */
                search?: string;
                /** @description limit */
                limit?: number;
                /** @description offset */
                offset?: number;
                /** @description unassigned */
                unassigned?: boolean;
                /** @description Exclude completed issues */
                open_only?: boolean;
                /** @description Updated within the last 24 hours */
                recently_updated?: boolean;
                /** @description due before */
                due_before?: string;
            };
            header?: never;
            path: {
                /** @description project id */
                project_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["IssueResponse"][];
                };
            };
        };
    };
    create_issue: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description project id */
                project_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateIssueRequest"];
            };
        };
        responses: {
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["IssueResponse"];
                };
            };
        };
    };
    list_project_sprints: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description project id */
                project_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SprintResponse"][];
                };
            };
        };
    };
    create_sprint: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description project id */
                project_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateSprintRequest"];
            };
        };
        responses: {
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["SprintResponse"];
                };
            };
        };
    };
    board: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description Project ID */
                project: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            /** @description Board WebSocket connection established */
            101: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    report: {
        parameters: {
            query?: {
                /** @description Sprint filter */
                sprint_id?: string;
            };
            header?: never;
            path: {
                /** @description Project ID */
                project: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ReportDay"][];
                };
            };
        };
    };
    complete_sprint: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description sprint id */
                sprint_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    start_sprint: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description sprint id */
                sprint_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    list_workspaces: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceResponse"][];
                };
            };
        };
    };
    create_workspace: {
        parameters: {
            query?: never;
            header?: never;
            path?: never;
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateWorkspaceRequest"];
            };
        };
        responses: {
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceResponse"];
                };
            };
        };
    };
    get_workspace: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceResponse"];
                };
            };
        };
    };
    update_workspace: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["UpdateWorkspaceRequest"];
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceResponse"];
                };
            };
        };
    };
    list_workspace_activity: {
        parameters: {
            query?: {
                /** @description Filter by issue */
                issue_id?: string;
            };
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ActivityLogResponse"][];
                };
            };
        };
    };
    upload_workspace_avatar: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        /** @description Image file in the file form field (PNG, JPEG, GIF, or WebP, max 2 MiB) */
        requestBody: {
            content: {
                "multipart/form-data": string;
            };
        };
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceResponse"];
                };
            };
        };
    };
    remove_workspace_avatar: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceResponse"];
                };
            };
        };
    };
    download_workspace_avatar: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "image/*": unknown;
                };
            };
        };
    };
    invite_member: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["InviteMemberRequest"];
            };
        };
        responses: {
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["InviteMemberResponse"];
                };
            };
        };
    };
    list_labels: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Label"][];
                };
            };
        };
    };
    create_label: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateLabelRequest"];
            };
        };
        responses: {
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Label"];
                };
            };
        };
    };
    list_members: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["WorkspaceMemberResponse"][];
                };
            };
        };
    };
    remove_member: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
                /** @description member user id */
                user_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            204: {
                headers: {
                    [name: string]: unknown;
                };
                content?: never;
            };
        };
    };
    list_workspace_my_work: {
        parameters: {
            query?: {
                /** @description Number of assignments to skip */
                offset?: number;
            };
            header?: never;
            path: {
                /** @description Workspace ID */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["MyWork"];
                };
            };
        };
    };
    list_workspace_projects: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ProjectResponse"][];
                };
            };
        };
    };
    create_project: {
        parameters: {
            query?: never;
            header?: never;
            path: {
                /** @description workspace id */
                workspace_id: string;
            };
            cookie?: never;
        };
        requestBody: {
            content: {
                "application/json": components["schemas"]["CreateProjectRequest"];
            };
        };
        responses: {
            201: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["ProjectResponse"];
                };
            };
        };
    };
    search: {
        parameters: {
            query: {
                /** @description Issue key or text */
                q: string;
            };
            header?: never;
            path: {
                /** @description Workspace ID */
                workspace: string;
            };
            cookie?: never;
        };
        requestBody?: never;
        responses: {
            200: {
                headers: {
                    [name: string]: unknown;
                };
                content: {
                    "application/json": components["schemas"]["Hit"][];
                };
            };
        };
    };
}
