export type Workspace = { id: string; name: string; revision: number; role: "owner" | "editor" | "viewer" };
export type SharedBoard = { id: number; name: string };
export type PublicBoard = { public_id: string; name: string; workspace_name: string };
export type PublicTask = { name: string; description?: string; done?: boolean; doing?: boolean; on_hold?: boolean; due?: string };
export type PublicBoardGraph = { name: string; description?: string; lists: { name: string; tasks: PublicTask[] }[] };
export type SharedTask = { id: number; list_id: number; name: string; description: string; done: boolean; doing: boolean; on_hold: boolean; due: string; has_due_date?: boolean; due_datetime?: string | null; comment_count?: number; tags?: { id?: number; name: string; color?: string | null }[] };
export type PrivateBoardGraph = { id: number; name: string; description?: string; lists: { id: number; name: string; tasks: SharedTask[] }[] };
export type SharedBoardLayout = { revision: number; board: { id: number; name: string; description: string; lists: { id: number; name: string; position: number; hidden: boolean; task_total: number; has_color: boolean; color?: string | null }[]; tags: { id: number; name: string; color?: string | null }[] } };
export type SharedTaskPage = { revision: number; page: { offset: number; limit: number; total: number; list: { id: number; board_id: number; name: string; task_total: number; tasks: SharedTask[] } } };
export type SharedComment = { id: number; message: string; added_at: string };
export type TaskPatch = Partial<Pick<SharedTask, "name" | "description" | "done" | "doing" | "on_hold" | "due">> & { expected_revision: number };
export type PublicBoardSettings = {
  public_id: string; workspace_id: string; board_id: number; public_label: string;
  hidden_list_ids: number[]; show_descriptions: boolean; show_tags: boolean;
  show_images: boolean; show_due_dates: boolean;
};
export type PublicBoardUpdate = Omit<PublicBoardSettings, "public_id" | "workspace_id"> & { published: boolean };
export type SharedAsset = { sha256: string; byte_len: number; name?: string | null };
export type TaskAttachment = { attachment_id: number; name: string; hash: string; byte_len: number | null };
export type PresignedUpload = { upload_url: string; hash: string; byte_len: number };
export class RateLimitError extends Error {
  constructor(public readonly retryAfterSeconds: number) { super(`The service is busy. Wait ${retryAfterSeconds} seconds before retrying.`); }
}
export class ServiceApi {
  constructor(private readonly token: () => string | null) {}
  async request<T>(path: string, init: RequestInit = {}): Promise<T> {
    const headers = new Headers(init.headers); headers.set("content-type", "application/json");
    const token = this.token(); if (token) headers.set("authorization", "Bearer " + token);
    const response = await fetch(path, { ...init, headers });
    const text = await response.text();
    // The app returns JSON, but an edge proxy can reject a request with a
    // plain-text 429. Check status before attempting to parse its response.
    if (response.status === 429) {
      const retryAfterSeconds = Math.max(1, Number(response.headers.get("retry-after")) || 60);
      throw new RateLimitError(retryAfterSeconds);
    }
    let body: unknown = {};
    if (text) {
      try { body = JSON.parse(text); }
      catch { if (response.ok) throw new Error("The service returned an invalid response."); }
    }
    if (!response.ok) throw new Error(typeof body === "object" && body && "error" in body ? String(body.error) : "Request failed (" + response.status + ")");
    return body as T;
  }
  publicBoards() { return this.request<PublicBoard[]>("/v1/public/boards"); }
  publicBoard(id: string) { return this.request<PublicBoardGraph>("/v1/public/boards/" + encodeURIComponent(id)); }
  workspaces() { return this.request<Workspace[]>("/v1/workspaces"); }
  sharedBoards(workspaceId: string) { return this.request<SharedBoard[]>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/boards`); }
  sharedBoard(workspaceId: string, boardId: number) { return this.request<PrivateBoardGraph>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/boards/${boardId}`); }
  sharedBoardLayout(workspaceId: string, boardId: number) { return this.request<SharedBoardLayout>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/boards/${boardId}/layout`); }
  sharedTaskPage(workspaceId: string, listId: number, offset: number, limit = 32) { return this.request<SharedTaskPage>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/lists/${listId}/tasks?offset=${offset}&limit=${limit}`); }
  updateTask(workspaceId: string, taskId: number, patch: TaskPatch) { return this.request<{ revision: number; task: SharedTask }>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/tasks/${taskId}`, { method: "PATCH", body: JSON.stringify(patch) }); }
  taskComments(workspaceId: string, taskId: number) { return this.request<{ revision: number; comments: SharedComment[] }>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/tasks/${taskId}/comments`); }
  addTaskComment(workspaceId: string, taskId: number, expected_revision: number, message: string) { return this.request<{ revision: number; comment: SharedComment }>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/tasks/${taskId}/comments`, { method: "POST", body: JSON.stringify({ expected_revision, message }) }); }
  sharedAssets(workspaceId: string) { return this.request<SharedAsset[]>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/assets`); }
  presignAsset(workspaceId: string, hash: string, byteLen: number, contentType: string) { return this.request<PresignedUpload>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/assets/presign`, { method: "POST", body: JSON.stringify({ hash, byte_len: byteLen, content_type: contentType }) }); }
  confirmAsset(workspaceId: string, hash: string, name?: string) { return this.request<SharedAsset>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/assets/confirm`, { method: "POST", body: JSON.stringify(name ? { hash, name } : { hash }) }); }
  taskAttachments(workspaceId: string, taskId: number) { return this.request<TaskAttachment[]>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/tasks/${taskId}/attachments`); }
  attachTaskAsset(workspaceId: string, taskId: number, hash: string, expectedRevision: number) { return this.request<{ revision: number; attachments: TaskAttachment[] }>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/tasks/${taskId}/attachments`, { method: "POST", body: JSON.stringify({ hash, expected_revision: expectedRevision }) }); }
  detachTaskAsset(workspaceId: string, taskId: number, attachmentId: number, expectedRevision: number) { return this.request<{ revision: number }>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/tasks/${taskId}/attachments/${attachmentId}?expected_revision=${expectedRevision}`, { method: "DELETE" }); }
  assetDownloadUrl(workspaceId: string, hash: string) { return this.request<{ url: string; name?: string | null }>(`/v1/shared-workspaces/${encodeURIComponent(workspaceId)}/assets/${hash}/download-url`); }
  publicBoardSettings(workspaceId: string) { return this.request<PublicBoardSettings[]>(`/v1/workspaces/${encodeURIComponent(workspaceId)}/public-boards`); }
  savePublicBoardSettings(workspaceId: string, update: PublicBoardUpdate) {
    return this.request<PublicBoardSettings | { published: false }>(`/v1/workspaces/${encodeURIComponent(workspaceId)}/public-boards`, { method: "PUT", body: JSON.stringify(update) });
  }
  login(email: string, password: string) { return this.request<{ token: string }>("/v1/auth/login", { method: "POST", body: JSON.stringify({ email, password }) }); }
  register(email: string, password: string) { return this.request<{ token: string }>("/v1/auth/register", { method: "POST", body: JSON.stringify({ email, password }) }); }
}
