import type { PrivateBoardGraph, PublicBoardSettings, PublicBoardUpdate, ServiceApi, SharedAsset, SharedBoard, TaskAttachment, SharedTask, Workspace } from "./api";
import { contentTypeFor, formatBytes, sha256Hex, uploadToPresignedUrl } from "./attachments";
import { hasActiveSession, tokenKey } from "./session";
import { boardScrollControls } from "./board-scroll";
import { discordLink } from "./community";
import { readableTextOn } from "./color";
import { icon, iconNode, type IconName } from "./icons";

const brand = '<img class="brand-logo" src="/taskitty-text.png" alt="Taskitty">';
/** Tag colour used when a tag has none of its own (Taskitty orange). */
const DEFAULT_TAG_COLOR = "#f97316";

function make(tag: keyof HTMLElementTagNameMap, text?: string) {
  const node = document.createElement(tag);
  if (text) node.textContent = text;
  return node;
}

/** A button with a leading icon; an empty label makes an icon-only button. */
function actionButton(label: string, iconName: IconName, className = ""): HTMLButtonElement {
  const button = document.createElement("button");
  button.type = "button";
  if (className) button.className = className;
  button.append(iconNode(iconName, 16));
  if (label) button.append(document.createTextNode(label));
  return button;
}

/** A section heading with a leading icon. */
function iconHeading(text: string, iconName: IconName): HTMLElement {
  const heading = make("h3");
  heading.append(iconNode(iconName), document.createTextNode(text));
  return heading;
}

/** A timestamp as people write it ("10 Dec 2026, 10:12"); the raw value if it cannot be read. */
function readableDate(value: string): string {
  const date = new Date(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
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
  root.innerHTML = `<main class="backstage-page"><nav class="site-nav"><a class="brand" href="/" aria-label="Taskitty home">${brand}</a><div><a href="/">${icon("arrow-left", 16)}Public home</a>${discordLink}</div></nav><p class="eyebrow">${icon("lock", 14)} PRIVATE WORKSPACE ADMINISTRATION</p><h1>Taskitty backstage</h1><section class="auth-card"><h2 class="auth-card-title">${icon("log-in", 22)}Sign in</h2><label>Email<input id="email" type="email" autocomplete="username"></label><label>Password<input id="password" type="password" autocomplete="current-password"></label><div><button id="login" type="button">${icon("log-in", 16)}Sign in</button></div><p class="muted">Accounts are created only by this server's administrator.</p><p id="notice" class="notice"></p></section></main>`;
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
  // The dialog sits on a dimmed backdrop; a click on the backdrop, the close
  // button or Escape dismisses it without saving.
  const backdrop = make("div"); backdrop.className = "task-editor-backdrop";
  const dialog = make("section"); dialog.className = "task-editor";
  dialog.setAttribute("role", "dialog"); dialog.setAttribute("aria-modal", "true"); dialog.setAttribute("aria-label", `Task: ${task.name}`);
  // The dialog reads top to bottom: what the task is (head), the work (main
  // column), its properties (side column), and what to do with it (foot).
  const body = make("div"); body.className = "task-editor-body";
  const title = document.createElement("input"); title.value = task.name; title.className = "task-title-input"; title.setAttribute("aria-label", "Title"); title.placeholder = "Task title";
  const description = document.createElement("textarea"); description.value = task.description || ""; description.id = "task-description"; description.placeholder = "Add more detail…";
  const done = document.createElement("input"); done.type = "checkbox"; done.checked = task.done;
  const doing = document.createElement("input"); doing.type = "checkbox"; doing.checked = task.doing;
  const hold = document.createElement("input"); hold.type = "checkbox"; hold.checked = task.on_hold;
  const due = document.createElement("input"); due.value = task.due || ""; due.placeholder = "No due date"; due.id = "task-due";
  const save = actionButton("Save task", "save");
  const cancel = actionButton("Cancel", "x", "secondary quiet");
  const close = actionButton("", "x", "secondary icon-button"); close.setAttribute("aria-label", "Close"); close.title = "Close";
  const commentInput = document.createElement("textarea"); commentInput.placeholder = "Write a comment"; commentInput.setAttribute("aria-label", "New comment");
  const commentSave = actionButton("Add comment", "send", "secondary");
  const comments = make("div"); comments.className = "comments";
  const readOnly = workspace.role === "viewer";
  for (const field of [title, description, done, doing, hold, due, save, commentInput, commentSave]) field.disabled = readOnly;

  const head = make("header"); head.className = "task-editor-head";
  const headBar = make("div"); headBar.className = "task-editor-bar";
  const crumb = make("span"); crumb.className = "task-editor-crumb"; crumb.append(iconNode("kanban", 14), document.createTextNode(workspace.name));
  const taskId = make("span", `#${task.id}`); taskId.className = "task-editor-id";
  headBar.append(crumb, taskId);
  if (readOnly) { const viewOnly = make("span"); viewOnly.className = "task-editor-readonly"; viewOnly.append(iconNode("lock", 13), document.createTextNode("View only")); headBar.append(viewOnly); }
  headBar.append(close);
  head.append(headBar, title);

  /** A headed section of the dialog; `forId` ties the heading to its field. */
  const section = (text: string, iconName: IconName, forId?: string) => {
    const block = make("section"); block.className = "task-section";
    const heading = iconHeading(text, iconName);
    if (forId) { const label = document.createElement("label"); label.htmlFor = forId; label.append(...Array.from(heading.childNodes)); heading.append(label); }
    block.append(heading);
    return block;
  };

  const main = make("div"); main.className = "task-editor-main";
  const descriptionSection = section("Description", "file-text", description.id); descriptionSection.append(description);
  const attachmentsSection = section("Attachments", "paperclip"); attachmentsSection.classList.add("attachments");
  const attachmentList = make("div"); attachmentList.className = "attachment-list";
  const attachmentStatus = make("p"); attachmentStatus.className = "attachment-status";
  const progressTrack = make("div"); progressTrack.className = "attachment-progress";
  const progressBar = make("span"); progressTrack.append(progressBar);
  attachmentsSection.append(attachmentList, attachmentStatus, progressTrack);
  const fileInput = document.createElement("input"); fileInput.type = "file"; fileInput.multiple = true; fileInput.setAttribute("aria-label", "Files to attach to this task");
  let attachButton: HTMLButtonElement | null = null;
  if (!readOnly) {
    attachButton = actionButton("Attach files", "paperclip", "secondary");
    const uploadRow = make("div"); uploadRow.className = "attach-upload";
    uploadRow.append(fileInput, attachButton); attachmentsSection.append(uploadRow);
  }
  const commentsSection = section("Comments", "message-square");
  const compose = make("div"); compose.className = "comment-compose"; compose.append(commentInput, commentSave);
  commentsSection.append(comments, compose);
  main.append(descriptionSection, attachmentsSection, commentsSection);

  const side = make("aside"); side.className = "task-editor-side"; side.setAttribute("aria-label", "Task details");
  const statusSection = section("Status", "check-circle");
  const flags = make("div"); flags.className = "state-toggles";
  // Each state is an on/off pill; the checkbox inside is what the keyboard and screen readers use.
  for (const [label, input] of [["Done", done], ["Doing", doing], ["On hold", hold]] as const) { const row = make("label"); row.className = "state-toggle"; row.append(input, make("span", label)); flags.append(row); }
  statusSection.append(flags);
  const dueSection = section("Due date", "calendar", due.id); dueSection.append(due);
  side.append(statusSection, dueSection);

  const foot = make("footer"); foot.className = "task-editor-foot";
  if (readOnly) foot.append(make("p", "You can view this workspace but not change it."));
  foot.append(cancel, save);
  body.append(main, side);
  dialog.append(head, body, foot); backdrop.append(dialog);
  const dismiss = () => { backdrop.remove(); document.removeEventListener("keydown", onKey); };
  const onKey = (event: KeyboardEvent) => { if (event.key === "Escape") dismiss(); };
  document.addEventListener("keydown", onKey);
  close.onclick = dismiss; cancel.onclick = dismiss;
  backdrop.onclick = event => { if (event.target === backdrop) dismiss(); };
  root.append(backdrop); close.focus();
  let revision = workspace.revision;
  let attachments: TaskAttachment[] = [];
  const renderAttachments = () => {
    attachmentList.replaceChildren(...attachments.map(att => {
      const row = make("div"); row.className = "attachment-row";
      const name = make("span", att.name); name.className = "attachment-name";
      const size = make("span", att.byte_len != null ? formatBytes(att.byte_len) : "size unknown"); size.className = "attachment-size";
      const download = actionButton("Download", "download", "secondary");
      download.onclick = async () => {
        try {
          const result = await api.assetDownloadUrl(workspace.id, att.hash);
          const link = document.createElement("a"); link.href = result.url; link.click();
        } catch (error) { showNotice(root, error instanceof Error ? error.message : "Could not get a download URL", true); }
      };
      row.append(name, size, download);
      if (!readOnly) {
        const remove = actionButton("Remove", "trash", "danger");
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
    comments.replaceChildren(...result.comments.map(comment => { const row = make("article"); row.className = "comment"; const when = document.createElement("time"); when.textContent = readableDate(comment.added_at); when.dateTime = comment.added_at; when.title = comment.added_at; row.append(make("p", comment.message), when); return row; }));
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
          for (const tag of task.tags.slice(0, 3)) { const label = make("span", tag.name); label.className = "task-tag"; const tagColor = tag.color || DEFAULT_TAG_COLOR; label.style.setProperty("--tag-color", tagColor); label.style.setProperty("--tag-text", readableTextOn(tagColor)); tags.append(label); }
          card.append(tags);
        }
        const meta = make("div"); meta.className = "card-meta";
        const state = task.done ? "Done" : task.doing ? "Doing" : task.on_hold ? "On hold" : "";
        if (state) meta.append(make("span", state));
        if (task.due) { const due = make("span"); due.className = "badge due"; due.append(iconNode("calendar", 13), document.createTextNode(`Due ${task.due.slice(0, 10)}`)); meta.append(due); }
        if (task.comment_count) { const comments = make("span"); comments.className = "meta-item"; comments.title = "Comments"; comments.append(iconNode("message-square", 13), document.createTextNode(String(task.comment_count))); meta.append(comments); }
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
          const openSettings = actionButton("Publishing settings", "sliders", "secondary publish-settings-button");
          stage.append(openSettings);
          openSettings.onclick = () => {
          const saved = byBoard.get(board.id);
          const settings = document.createElement("dialog"); settings.className = "publish-dialog";
          settings.setAttribute("aria-labelledby", "publish-dialog-title");
          const form = make("form") as HTMLFormElement; form.className = "publish-card";
          const header = make("header"); header.className = "publish-head";
          const heading = make("div"); const headingTitle = make("h2", "Publishing settings"); headingTitle.id = "publish-dialog-title";
          const boardName = make("p", board.name); boardName.className = "publish-board-name";
          heading.append(headingTitle, boardName);
          const close = actionButton("", "x", "secondary icon-button"); close.setAttribute("aria-label", "Close publishing settings");
          close.onclick = () => settings.close();
          header.append(heading, close); form.append(header);
          const published = make("label"); const enabled = document.createElement("input");
          enabled.type = "checkbox"; enabled.name = "published"; enabled.checked = Boolean(saved);
          published.className = "publish-toggle";
          const publishedCopy = make("span"); publishedCopy.append(make("strong", "Publish this board"), make("small", "Anyone with the link can view it. They cannot change anything."));
          published.append(enabled, publishedCopy); form.append(published);
          const title = make("label", "Public title"); const titleInput = document.createElement("input");
          titleInput.name = "public_label"; titleInput.maxLength = 120; titleInput.value = saved?.public_label || ""; titleInput.placeholder = board.name;
          title.append(titleInput); form.append(title);
          const hidden = make("fieldset"); hidden.className = "publish-lists"; hidden.append(make("legend", "Hide lists from visitors"));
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
          const optionList = make("fieldset"); optionList.className = "publish-options"; optionList.append(make("legend", "Visible task details"));
          for (const [name, label, checked] of options) {
            const row = make("label"); const check = document.createElement("input"); check.type = "checkbox"; check.name = name; check.checked = checked;
            row.append(check, document.createTextNode(` ${label}`)); optionList.append(row);
          }
          const status = make("p"); status.className = "publish-status"; status.setAttribute("role", "status");
          const footer = make("footer"); footer.className = "publish-footer";
          const cancel = actionButton("Cancel", "x", "secondary"); cancel.onclick = () => settings.close();
          const save = actionButton("Save settings", "save"); save.type = "submit";
          footer.append(cancel, save); form.append(optionList, status, footer);
          form.onsubmit = event => {
            event.preventDefault();
            save.disabled = true;
            void saveBoardSettings(root, api, workspace, board, form).then(result => {
              save.disabled = false;
              if (!result) { status.textContent = root.querySelector("#notice")?.textContent || "Could not save settings."; return; }
              if ("published" in result && result.published === false) byBoard.delete(board.id);
              else byBoard.set(board.id, result as PublicBoardSettings);
              settings.close();
            });
          };
          settings.append(form); root.append(settings);
          settings.addEventListener("close", () => { settings.remove(); openSettings.focus(); }, { once: true });
          settings.showModal(); close.focus();
          };
        }
        renderTaskBrowser(root, api, workspace, graph, stage);
      } catch (error) {
        if (renderId === workspaceRenderId && currentBoardRender === boardRenderId) stage.textContent = error instanceof Error ? error.message : "Could not load this board.";
      }
    };
    for (const board of boards) {
      const button = actionButton(board.name, "kanban", "board-choice");
      button.dataset.boardId = String(board.id);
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
  root.innerHTML = `<main class="backstage-page backstage-board-page"><nav class="site-nav"><a class="brand" href="/" aria-label="Taskitty home">${brand}</a><div><a href="/">${icon("arrow-left", 16)}Public home</a>${discordLink}<button id="logout" class="secondary" type="button">${icon("log-out", 16)}Sign out</button></div></nav><p class="eyebrow">${icon("lock", 14)} PRIVATE WORKSPACE ADMINISTRATION</p><h1>Taskitty backstage</h1><p id="notice" class="notice"></p><section class="admin-layout"><aside id="workspaces" class="workspace-list">Loading workspaces…</aside><section id="content" class="publish-list">Choose a workspace.</section></section></main>`;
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
