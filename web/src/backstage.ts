import type { PrivateBoardGraph, PublicBoardSettings, PublicBoardUpdate, ServiceApi, SharedAsset, SharedBoard, TaskAttachment, SharedTask, Workspace } from "./api";
import { contentTypeFor, formatBytes, sha256Hex, uploadToPresignedUrl } from "./attachments";
import { hasActiveSession, tokenKey } from "./session";
import { boardScrollControls } from "./board-scroll";
import { discordLink } from "./community";

const brand = '<img class="brand-logo" src="/taskitty-text.png" alt="Taskitty">';

function make(tag: keyof HTMLElementTagNameMap, text?: string) {
  const node = document.createElement(tag);
  if (text) node.textContent = text;
  return node;
}

function showNotice(root: HTMLElement, message: string, error = false) {
  const notice = root.querySelector<HTMLElement>("#notice");
  if (notice) {
    notice.textContent = message;
    notice.className = error ? "notice error" : "notice";
  }
}

async function authenticate(root: HTMLElement, api: ServiceApi) {
  const email = root.querySelector<HTMLInputElement>("#email")?.value.trim() || "";
  const password = root.querySelector<HTMLInputElement>("#password")?.value || "";
  if (!email || !password) return showNotice(root, "Enter your email and password.", true);
  try {
    const result = await api.login(email, password);
    sessionStorage.setItem(tokenKey, result.token);
    await renderBackstage(root, api);
  } catch (error) {
    showNotice(root, error instanceof Error ? error.message : "Sign-in failed", true);
  }
}

function renderAuth(root: HTMLElement, api: ServiceApi) {
  root.innerHTML = `<main class="backstage-page"><nav class="site-nav"><a class="brand" href="/" aria-label="Taskitty home">${brand}</a><div><a href="/">← Public home</a>${discordLink}</div></nav><p class="eyebrow">PRIVATE WORKSPACE ADMINISTRATION</p><h1>Taskitty backstage</h1><section class="auth-card"><label>Email<input id="email" type="email" autocomplete="username"></label><label>Password<input id="password" type="password" autocomplete="current-password"></label><div><button id="login">Sign in</button></div><p class="muted">Accounts are created only by this server's administrator.</p><p id="notice" class="notice"></p></section></main>`;
  root.querySelector<HTMLButtonElement>("#login")!.onclick = () => void authenticate(root, api);
}

async function saveBoardSettings(root: HTMLElement, api: ServiceApi, workspace: Workspace, board: SharedBoard, form: HTMLFormElement) {
  const data = new FormData(form);
  const update: PublicBoardUpdate = {
    board_id: board.id,
    published: data.has("published"),
    public_label: String(data.get("public_label") || "").trim(),
    hidden_list_ids: data.getAll("hidden_list_ids").map(value => Number(value)),
    show_descriptions: data.has("show_descriptions"),
    show_tags: data.has("show_tags"),
    show_images: data.has("show_images"),
    show_due_dates: data.has("show_due_dates"),
  };
  try {
    const saved = await api.savePublicBoardSettings(workspace.id, update);
    showNotice(root, update.published ? `Saved public settings for ${board.name}.` : `${board.name} is no longer public.`);
    return saved;
  } catch (error) {
    showNotice(root, error instanceof Error ? error.message : "Could not save public board settings", true);
  }
}

async function openTask(root: HTMLElement, api: ServiceApi, workspace: Workspace, task: SharedTask) {
  const dialog = make("section"); dialog.className = "task-editor";
  const title = document.createElement("input"); title.value = task.name;
  const description = document.createElement("textarea"); description.value = task.description || "";
  const done = document.createElement("input"); done.type = "checkbox"; done.checked = task.done;
  const doing = document.createElement("input"); doing.type = "checkbox"; doing.checked = task.doing;
  const hold = document.createElement("input"); hold.type = "checkbox"; hold.checked = task.on_hold;
  const due = document.createElement("input"); due.value = task.due || ""; due.placeholder = "Due date";
  const save = make("button", "Save task") as HTMLButtonElement;
  const close = make("button", "Close") as HTMLButtonElement; close.className = "secondary";
  const commentInput = document.createElement("textarea"); commentInput.placeholder = "Write a comment";
  const commentSave = make("button", "Add comment") as HTMLButtonElement;
  const comments = make("div"); comments.className = "comments";
  const readOnly = workspace.role === "viewer";
  for (const field of [title, description, done, doing, hold, due, save, commentInput, commentSave]) field.disabled = readOnly;
  dialog.append(close, make("h2", task.name), make("label", "Title"), title, make("label", "Description"), description);
  const flags = make("div"); flags.className = "options";
  for (const [label, input] of [["Done", done], ["Doing", doing], ["On hold", hold]] as const) { const row = make("label"); row.append(input, document.createTextNode(` ${label}`)); flags.append(row); }
  const attachmentsSection = make("section"); attachmentsSection.className = "attachments";
  attachmentsSection.append(make("h3", "Attachments"));
  const attachmentList = make("div"); attachmentList.className = "attachment-list";
  const attachmentStatus = make("p"); attachmentStatus.className = "attachment-status";
  const progressTrack = make("div"); progressTrack.className = "attachment-progress";
  const progressBar = make("span"); progressTrack.append(progressBar);
  attachmentsSection.append(attachmentList, attachmentStatus, progressTrack);
  const fileInput = document.createElement("input"); fileInput.type = "file"; fileInput.multiple = true; fileInput.setAttribute("aria-label", "Files to attach to this task");
  let attachButton: HTMLButtonElement | null = null;
  if (!readOnly) {
    attachButton = make("button", "Attach files") as HTMLButtonElement;
    const uploadRow = make("div"); uploadRow.className = "attach-upload";
    uploadRow.append(fileInput, attachButton); attachmentsSection.append(uploadRow);
  }
  dialog.append(flags, make("label", "Due date"), due, attachmentsSection, save, make("h3", "Comments"), comments, commentInput, commentSave);
  close.onclick = () => dialog.remove(); root.append(dialog);
  let revision = workspace.revision;
  let attachments: TaskAttachment[] = [];
  const renderAttachments = () => {
    attachmentList.replaceChildren(...attachments.map(att => {
      const row = make("div"); row.className = "attachment-row";
      const name = make("span", att.name); name.className = "attachment-name";
      const size = make("span", att.byte_len != null ? formatBytes(att.byte_len) : "size unknown"); size.className = "attachment-size";
      const download = make("button", "Download") as HTMLButtonElement;
      download.onclick = async () => {
        try {
          const result = await api.assetDownloadUrl(workspace.id, att.hash);
          const link = document.createElement("a"); link.href = result.url; link.click();
        } catch (error) { showNotice(root, error instanceof Error ? error.message : "Could not get a download URL", true); }
      };
      row.append(name, size, download);
      if (!readOnly) {
        const remove = make("button", "Remove") as HTMLButtonElement; remove.className = "danger";
        remove.onclick = async () => {
          try {
            const result = await api.detachTaskAsset(workspace.id, task.id, att.attachment_id, workspace.revision);
            workspace.revision = result.revision; revision = result.revision;
            attachments = await api.taskAttachments(workspace.id, task.id); renderAttachments(); showNotice(root, "Attachment removed.");
          } catch (error) { showNotice(root, error instanceof Error ? error.message : "Could not remove attachment", true); }
        };
        row.append(remove);
      }
      return row;
    }));
  };
  const setProgress = (fraction: number) => { progressBar.style.width = `${Math.round(fraction * 100)}%`; };
  if (attachButton) {
    attachButton.onclick = async () => {
      const files = Array.from(fileInput.files ?? []);
      if (!files.length) return;
      attachButton.disabled = true; progressTrack.style.display = "block"; setProgress(0);
      try {
        let manifest: SharedAsset[] | null = null;
        for (const file of files) {
          attachmentStatus.textContent = `Hashing ${file.name}…`;
          const hash = await sha256Hex(await file.arrayBuffer());
          if (attachments.some(att => att.hash === hash)) { attachmentStatus.textContent = `${file.name} is already attached.`; continue; }
          manifest ??= await api.sharedAssets(workspace.id);
          if (!manifest.some(asset => asset.sha256 === hash)) {
            const contentType = contentTypeFor(file);
            attachmentStatus.textContent = `Requesting upload slot for ${file.name}…`;
            const presigned = await api.presignAsset(workspace.id, hash, file.size, contentType);
            attachmentStatus.textContent = `Uploading ${file.name}…`;
            await uploadToPresignedUrl(presigned.upload_url, file, contentType, setProgress);
            attachmentStatus.textContent = `Confirming ${file.name} with the server…`;
            await api.confirmAsset(workspace.id, hash, file.name);
          } else {
            attachmentStatus.textContent = `Linking ${file.name} to this task…`;
          }
          const result = await api.attachTaskAsset(workspace.id, task.id, hash, workspace.revision);
          workspace.revision = result.revision; revision = result.revision; attachments = result.attachments; renderAttachments();
          attachmentStatus.textContent = `Attached ${file.name}.`;
        }
        fileInput.value = "";
      } catch (error) {
        showNotice(root, error instanceof Error ? error.message : "Attachment upload failed", true);
      } finally {
        attachButton.disabled = false; progressTrack.style.display = "none";
      }
    };
  }
  const loadComments = async () => {
    const result = await api.taskComments(workspace.id, task.id); revision = result.revision;
    comments.replaceChildren(...result.comments.map(comment => { const row = make("article"); row.className = "comment"; row.append(make("p", comment.message), make("small", comment.added_at)); return row; }));
  };
  try { await loadComments(); } catch (error) { comments.textContent = error instanceof Error ? error.message : "Could not load comments."; }
  try { attachments = await api.taskAttachments(workspace.id, task.id); renderAttachments(); } catch (error) { attachmentList.append(make("p", error instanceof Error ? error.message : "Could not load attachments.")); }
  save.onclick = async () => {
    try {
      const result = await api.updateTask(workspace.id, task.id, { expected_revision: revision, name: title.value.trim(), description: description.value, done: done.checked, doing: doing.checked, on_hold: hold.checked, due: due.value });
      workspace.revision = result.revision; revision = result.revision; showNotice(root, "Task saved."); await renderWorkspace(root, api, workspace);
    } catch (error) { showNotice(root, error instanceof Error ? error.message : "Could not save task", true); }
  };
  commentSave.onclick = async () => {
    if (!commentInput.value.trim()) return;
    try { const result = await api.addTaskComment(workspace.id, task.id, revision, commentInput.value); workspace.revision = result.revision; revision = result.revision; commentInput.value = ""; await loadComments(); showNotice(root, "Comment added."); }
    catch (error) { showNotice(root, error instanceof Error ? error.message : "Could not add comment", true); }
  };
}

function renderTaskBrowser(root: HTMLElement, api: ServiceApi, workspace: Workspace, graph: PrivateBoardGraph, target: HTMLElement) {
  const panel = make("section"); panel.className = "task-browser desktop-board";
  const header = make("header"); header.className = "board-header";
  const titleBlock = make("div"); titleBlock.className = "board-title-block";
  const titleRow = make("div"); titleRow.className = "board-title-row"; titleRow.append(make("h2", graph.name));
  titleBlock.append(titleRow, make("p", graph.description || "Plan, prioritise, and ship the work that matters."));
  const summary = make("div"); summary.className = "board-summary";
  const taskTotal = graph.lists.reduce((count, list) => count + list.tasks.length, 0);
  summary.append(make("span", `${graph.lists.length} lists`), make("span", `${taskTotal} tasks`));
  const actions = make("div"); actions.className = "board-actions";
  const search = document.createElement("input"); search.className = "board-search"; search.type = "search"; search.placeholder = "Search tasks…"; search.setAttribute("aria-label", "Search tasks on this board");
  actions.append(search); header.append(titleBlock, summary, actions);
  const columns = make("div"); columns.className = "lists";
  actions.append(boardScrollControls(columns));
  const renderColumns = (query = "") => {
    const needle = query.trim().toLocaleLowerCase();
    const visibleLists = graph.lists.map(list => ({ ...list, tasks: list.tasks.filter(task => !needle || `${task.name} ${task.description} ${(task.tags || []).map(tag => tag.name).join(" ")}`.toLocaleLowerCase().includes(needle)) }));
    columns.replaceChildren(...visibleLists.map(list => {
      const column = make("section"); column.className = "list";
      const listHeader = make("header"); listHeader.className = "list-head";
      const dot = make("span"); dot.className = "list-title-dot";
      listHeader.append(dot, make("span", list.name), make("span", String(list.tasks.length)));
      listHeader.lastElementChild!.className = "count";
      const cards = make("div"); cards.className = "cards";
      for (const task of list.tasks) {
        const card = make("button") as HTMLButtonElement; card.type = "button"; card.className = `card task-choice${task.done ? " done" : ""}`;
        const top = make("div"); top.className = "card-top"; const cardTitle = make("span", task.name); cardTitle.className = "card-title"; top.append(cardTitle); card.append(top);
        if (task.description.trim()) { const description = make("p", task.description); description.className = "task-description"; card.append(description); }
        if (task.tags?.length) {
          const tags = make("div"); tags.className = "task-tags";
          for (const tag of task.tags.slice(0, 3)) { const label = make("span", tag.name); label.className = "task-tag"; label.style.setProperty("--tag-color", tag.color || "#f97316"); tags.append(label); }
          card.append(tags);
        }
        const meta = make("div"); meta.className = "card-meta";
        const state = task.done ? "Done" : task.doing ? "Doing" : task.on_hold ? "On hold" : "";
        if (state) meta.append(make("span", state));
        if (task.due) { const due = make("span", `Due ${task.due.slice(0, 10)}`); due.className = "badge due"; meta.append(due); }
        if (task.comment_count) { const comments = make("span", `▱ ${task.comment_count}`); comments.className = "meta-item"; meta.append(comments); }
        if (meta.childElementCount) card.append(meta);
        card.onclick = () => void openTask(root, api, workspace, task);
        cards.append(card);
      }
      column.append(listHeader, cards);
      if (needle && !list.tasks.length) column.hidden = true;
      return column;
    }));
    if (!graph.lists.length) columns.innerHTML = '<div class="empty-state"><div><strong>This board has no lists yet</strong><p>Lists will appear here when they are added in Taskitty.</p></div></div>';
    else if (needle && !visibleLists.some(list => list.tasks.length)) columns.innerHTML = '<div class="empty-state"><div><strong>No matching tasks</strong><p>Try a different word or clear the search field.</p></div></div>';
  };
  search.oninput = () => renderColumns(search.value);
  renderColumns(); panel.append(header, columns);
  target.append(panel);
}

let workspaceRenderId = 0;
async function renderWorkspace(root: HTMLElement, api: ServiceApi, workspace: Workspace) {
  const renderId = ++workspaceRenderId;
  const content = root.querySelector<HTMLElement>("#content");
  if (!content) return;
  content.textContent = "Loading boards…";
  try {
    const [boards, savedSettings] = await Promise.all([api.sharedBoards(workspace.id), workspace.role === "owner" ? api.publicBoardSettings(workspace.id) : Promise.resolve([])]);
    if (renderId !== workspaceRenderId) return;
    const byBoard = new Map(savedSettings.map(item => [item.board_id, item]));
    content.replaceChildren();
    if (!boards.length) { content.textContent = "This workspace has no boards yet."; return; }
    const switcher = make("nav"); switcher.className = "board-switcher"; switcher.setAttribute("aria-label", "Boards in this workspace");
    const stage = make("div"); stage.className = "board-stage";
    content.append(switcher, stage);
    let selectedBoardId: number | null = null;
    let boardRenderId = 0;
    const showBoard = async (board: SharedBoard) => {
      if (selectedBoardId === board.id && stage.querySelector(".desktop-board")) return;
      selectedBoardId = board.id;
      const currentBoardRender = ++boardRenderId;
      for (const button of Array.from(switcher.querySelectorAll<HTMLButtonElement>("button"))) {
        const active = button.dataset.boardId === String(board.id);
        button.classList.toggle("selected", active);
        button.setAttribute("aria-current", active ? "page" : "false");
      }
      stage.textContent = "Loading board…";
      try {
        const graph = await api.sharedBoard(workspace.id, board.id);
        if (renderId !== workspaceRenderId || currentBoardRender !== boardRenderId) return;
        stage.replaceChildren();
        if (workspace.role === "owner") {
          const saved = byBoard.get(board.id);
          const settings = make("details"); settings.className = "publish-settings";
          settings.append(make("summary", "⚙ Publishing settings"));
          const form = make("form") as HTMLFormElement; form.className = "publish-card";
          form.append(make("h2", board.name));
          const published = make("label"); const enabled = document.createElement("input");
          enabled.type = "checkbox"; enabled.name = "published"; enabled.checked = Boolean(saved);
          published.append(enabled, document.createTextNode(" Publish this board")); form.append(published);
          const title = make("label", "Public title"); const titleInput = document.createElement("input");
          titleInput.name = "public_label"; titleInput.maxLength = 120; titleInput.value = saved?.public_label || ""; titleInput.placeholder = board.name;
          title.append(titleInput); form.append(title);
          const hidden = make("fieldset"); hidden.append(make("legend", "Hide lists from visitors"));
          for (const list of graph.lists) {
            const row = make("label"); const check = document.createElement("input");
            check.type = "checkbox"; check.name = "hidden_list_ids"; check.value = String(list.id); check.checked = Boolean(saved?.hidden_list_ids.includes(list.id));
            row.append(check, document.createTextNode(` ${list.name}`)); hidden.append(row);
          }
          form.append(hidden);
          const options: Array<[keyof Pick<PublicBoardSettings, "show_descriptions" | "show_tags" | "show_images" | "show_due_dates">, string, boolean]> = [
            ["show_descriptions", "Show task descriptions", saved?.show_descriptions ?? true], ["show_tags", "Show task tags", saved?.show_tags ?? true],
            ["show_images", "Show task images", saved?.show_images ?? false], ["show_due_dates", "Show due dates", saved?.show_due_dates ?? true],
          ];
          const optionList = make("div"); optionList.className = "options";
          for (const [name, label, checked] of options) {
            const row = make("label"); const check = document.createElement("input"); check.type = "checkbox"; check.name = name; check.checked = checked;
            row.append(check, document.createTextNode(` ${label}`)); optionList.append(row);
          }
          form.append(optionList); const save = make("button", "Save publishing settings") as HTMLButtonElement; save.type = "submit"; form.append(save);
          form.onsubmit = event => {
            event.preventDefault();
            void saveBoardSettings(root, api, workspace, board, form).then(result => {
              if (!result) return;
              if ("published" in result && result.published === false) byBoard.delete(board.id);
              else byBoard.set(board.id, result as PublicBoardSettings);
            });
          };
          settings.append(form); stage.append(settings);
        }
        renderTaskBrowser(root, api, workspace, graph, stage);
      } catch (error) {
        if (renderId === workspaceRenderId && currentBoardRender === boardRenderId) stage.textContent = error instanceof Error ? error.message : "Could not load this board.";
      }
    };
    for (const board of boards) {
      const button = make("button", `▤ ${board.name}`) as HTMLButtonElement;
      button.type = "button"; button.className = "board-choice"; button.dataset.boardId = String(board.id);
      button.onclick = () => void showBoard(board);
      switcher.append(button);
    }
    void showBoard(boards[0]);
  } catch (error) {
    if (renderId === workspaceRenderId) content.textContent = error instanceof Error ? error.message : "Could not load workspace boards.";
  }
}

export async function renderBackstage(root: HTMLElement, api: ServiceApi) {
  if (!hasActiveSession()) return renderAuth(root, api);
  root.innerHTML = `<main class="backstage-page backstage-board-page"><nav class="site-nav"><a class="brand" href="/" aria-label="Taskitty home">${brand}</a><div><a href="/">← Public home</a>${discordLink}<button id="logout" class="secondary">Sign out</button></div></nav><p class="eyebrow">PRIVATE WORKSPACE ADMINISTRATION</p><h1>Taskitty backstage</h1><p id="notice" class="notice"></p><section class="admin-layout"><aside id="workspaces" class="workspace-list">Loading workspaces…</aside><section id="content" class="publish-list">Choose a workspace.</section></section></main>`;
  root.querySelector<HTMLButtonElement>("#logout")!.onclick = () => { sessionStorage.removeItem(tokenKey); renderAuth(root, api); };
  try {
    const workspaces = await api.workspaces();
    const list = root.querySelector<HTMLElement>("#workspaces")!;
    list.replaceChildren(...workspaces.map(workspace => {
      const button = make("button", workspace.name) as HTMLButtonElement; button.className = "workspace-choice";
      button.onclick = () => {
        for (const choice of Array.from(list.querySelectorAll<HTMLButtonElement>(".workspace-choice"))) choice.classList.toggle("selected", choice === button);
        void renderWorkspace(root, api, workspace);
      }; return button;
    }));
    if (!workspaces.length) list.textContent = "No shared workspaces are available for this account.";
  } catch (error) {
    showNotice(root, error instanceof Error ? error.message : "Session expired. Sign in again.", true);
  }
}
