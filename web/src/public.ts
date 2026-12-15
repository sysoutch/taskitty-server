import type { PublicBoardGraph, PublicBoard, ServiceApi } from "./api";
import { hasActiveSession } from "./session";
import { boardScrollControls } from "./board-scroll";
import { discordLink } from "./community";
import { icon } from "./icons";

const brand = `<img class="brand-logo" src="/taskitty-text.png" alt="Taskitty">`;

function navigation(backLabel?: string) {
  const back = backLabel ? `<a href="/">${icon("arrow-left", 16)}${backLabel}</a>` : "";
  const backstage = hasActiveSession()
    ? `<a class="nav-button" href="/backstage">${icon("lock", 16)}Open Backstage</a>`
    : "";
  return `<nav class="site-nav" aria-label="Main navigation"><a class="brand" href="/" aria-label="Taskitty home">${brand}</a><div>${back}${discordLink}${backstage}</div></nav>`;
}

function shell(body: string, backLabel?: string, boardView = false) {
  return `<main class="site-shell${boardView ? " board-shell" : ""}">${navigation(backLabel)}${body}</main>`;
}

function status(task: PublicBoardGraph["lists"][number]["tasks"][number]) {
  if (task.done) return "Done";
  if (task.doing) return "Doing";
  if (task.on_hold) return "On hold";
  return task.due ? `Due ${task.due}` : "Open";
}

export async function renderPublicHome(root: HTMLElement, api: ServiceApi) {
  root.innerHTML = shell(`
    <section class="hero">
      <div class="hero-copy">
        <p class="eyebrow"><span class="eyebrow-dot"></span> YOUR WORK, IN GOOD ORDER</p>
        <h1>Make room<br>for <em>good work.</em></h1>
        <p class="hero-lede">Taskitty is a friendly workspace for planning projects, keeping everyday tasks moving, and seeing what matters next.</p>
        <a class="hero-link" href="#public-boards">Explore public boards ${icon("arrow-down")}</a>
      </div>
      <div class="hero-art" aria-hidden="true">
        <div class="art-sun"></div><div class="art-board"><div class="art-board-top"><span></span><span></span><span></span><b>WEEKLY PLAN</b></div>
          <div class="art-columns"><div><small>TO DO</small><i class="art-task yellow"></i><i class="art-task"></i></div><div><small>IN PROGRESS</small><i class="art-task orange"></i><i class="art-task"></i></div><div><small>DONE</small><i class="art-task blue"></i></div></div>
          <span class="art-paw">🐾</span>
        </div>
        <span class="art-note">one thing<br>at a time ✨</span>
      </div>
    </section>

    <section class="intro" aria-labelledby="intro-title">
      <div><p class="eyebrow">A LITTLE ABOUT TASKITTY</p><h2 id="intro-title">Projects feel lighter<br>when they have a place.</h2></div>
      <p>Bring your plans and tasks together in workspaces. Sort work into boards and lists, add details and due dates, and keep progress visible. Taskitty is built for focused personal work and shared projects alike.</p>
    </section>

    <section class="project-links" aria-labelledby="project-links-title">
      <div class="section-heading"><div><p class="eyebrow">BUILD WITH TASKITTY</p><h2 id="project-links-title">Choose your way in.</h2></div><p>Use the client that fits your day, or host your own shared service.</p></div>
      <div class="project-card-grid">
        <a class="project-card project-client" href="https://github.com/sysoutch/Taskitty" target="_blank" rel="noopener noreferrer"><span class="project-icon">${icon("monitor", 22)}</span><span class="project-type">DESKTOP CLIENT</span><strong>Taskitty</strong><p>The local-first Rust desktop app for focused work and online workspaces.</p><span class="project-link">View on GitHub ${icon("arrow-up-right", 15)}</span></a>
        <a class="project-card project-mobile" href="https://github.com/sysoutch/Taskitty-Go" target="_blank" rel="noopener noreferrer"><span class="project-icon">${icon("smartphone", 22)}</span><span class="project-type">ANDROID CLIENT</span><strong>Taskitty Go</strong><p>Keep an online workspace close at hand from your Android device.</p><span class="project-link">View on GitHub ${icon("arrow-up-right", 15)}</span></a>
        <a class="project-card project-server" href="https://github.com/sysoutch/taskitty-server" target="_blank" rel="noopener noreferrer"><span class="project-icon">${icon("server", 22)}</span><span class="project-type">SELF-HOSTED SERVICE</span><strong>Taskitty Server</strong><p>Run your own shared API and browser workspace on a Debian server you control.</p><span class="project-link">View on GitHub ${icon("arrow-up-right", 15)}</span></a>
      </div>
    </section>
    <section class="feature-grid" aria-label="How Taskitty helps">
      <article class="feature-card feature-yellow"><span class="feature-icon">${icon("kanban", 22)}</span><h3>See the whole plan</h3><p>Boards and lists turn a busy project into clear, manageable steps.</p></article>
      <article class="feature-card feature-orange"><span class="feature-icon">${icon("trending-up", 22)}</span><h3>Keep work moving</h3><p>Track what is next, what is underway, and what is already finished.</p></article>
      <article class="feature-card feature-blue"><span class="feature-icon">${icon("house", 22)}</span><h3>Make it yours</h3><p>This Taskitty site is hosted by its owner. Only boards they choose to publish appear below.</p></article>
    </section>

    <section id="public-boards" class="public-section">
      <div class="section-heading"><div><p class="eyebrow">OPEN TO EVERYONE</p><h2>Public boards</h2></div><p>Explore the work the owner has chosen to share.</p></div>
      <section id="boards" class="boards" aria-live="polite">Loading public boards…</section>
    </section>
    <footer class="site-footer"><a class="brand" href="/" aria-label="Taskitty home">${brand}</a><span>Thoughtful plans. Happier progress.</span></footer>
  `);
  const boards = root.querySelector<HTMLElement>("#boards");
  if (!boards) return;
  try {
    const items: PublicBoard[] = await api.publicBoards();
    boards.replaceChildren(...items.map(item => {
      const card = document.createElement("a");
      card.className = "public-board-card";
      card.href = "/?board=" + encodeURIComponent(item.public_id);
      card.innerHTML = `<span class="board-kicker">${icon("globe", 13)}PUBLIC BOARD</span><strong></strong><small></small><span class="board-arrow">${icon("arrow-up-right", 20)}</span>`;
      card.querySelector("strong")!.textContent = item.name;
      card.querySelector("small")!.textContent = item.workspace_name;
      return card;
    }));
    if (!items.length) boards.innerHTML = '<div class="empty-state"><span aria-hidden="true">🐾</span><div><strong>No public boards yet</strong><p>When the owner publishes a board, you will find it here.</p></div></div>';
  } catch {
    boards.innerHTML = `<div class="empty-state error-state"><span>${icon("circle-alert", 22)}</span><div><strong>Boards could not be loaded</strong><p>Please try again in a moment.</p><button id="retry-boards" class="text-button">Try again</button></div></div>`;
    boards.querySelector<HTMLButtonElement>("#retry-boards")!.onclick = () => void renderPublicHome(root, api);
  }
}

export async function renderPublicBoard(root: HTMLElement, api: ServiceApi, id: string) {
  root.innerHTML = shell(`<section class="public-board-page desktop-board"><header class="board-header"><div class="board-title-block"><p class="eyebrow">${icon("globe", 14)} PUBLIC BOARD</p><div class="board-title-row"><h1 id="board-title">Loading…</h1></div><p id="board-description" class="muted"></p></div><div id="board-summary" class="board-summary"></div></header><section id="lists" class="lists" aria-label="Board lists"></section></section>`, "All public boards", true);
  try {
    const board = await api.publicBoard(id);
    root.querySelector("#board-title")!.textContent = board.name;
    root.querySelector("#board-description")!.textContent = board.description || "";
    const taskTotal = board.lists.reduce((count, list) => count + list.tasks.length, 0);
    root.querySelector("#board-summary")!.replaceChildren(...[`${board.lists.length} lists`, `${taskTotal} tasks`].map(label => {
      const badge = document.createElement("span"); badge.textContent = label; return badge;
    }));
    const lists = root.querySelector<HTMLElement>("#lists")!;
    root.querySelector(".public-board-page .board-header")!.append(boardScrollControls(lists));
    lists.replaceChildren(...board.lists.map(list => {
      const column = document.createElement("section"); column.className = "list";
      const heading = document.createElement("header"); heading.className = "list-head";
      const dot = document.createElement("span"); dot.className = "list-title-dot";
      const name = document.createElement("h2"); name.textContent = list.name;
      const count = document.createElement("span"); count.className = "count"; count.textContent = String(list.tasks.length);
      heading.append(dot, name, count);
      const cards = document.createElement("div"); cards.className = "cards";
      for (const task of list.tasks) {
        const card = document.createElement("article");
        card.className = "task-choice" + (task.done ? " done" : "");
        const title = document.createElement("strong"); title.className = "card-title"; title.textContent = task.name;
        card.append(title);
        if (task.description) { const description = document.createElement("p"); description.className = "task-description"; description.textContent = task.description; card.append(description); }
        const meta = document.createElement("div"); meta.className = "card-meta"; meta.textContent = status(task);
        card.append(meta); cards.append(card);
      }
      if (!list.tasks.length) { const empty = document.createElement("p"); empty.className = "list-empty"; empty.textContent = "No tasks in this list"; cards.append(empty); }
      column.append(heading, cards);
      return column;
    }));
    if (!board.lists.length) lists.innerHTML = `<div class="empty-state"><span>${icon("kanban", 22)}</span><div><strong>No lists yet</strong><p>This board has no visible lists.</p></div></div>`;
  } catch {
    root.innerHTML = shell(`<section class="empty-state error-state"><span>${icon("circle-alert", 22)}</span><div><h1>Board unavailable</h1><p>This board may have been unpublished or changed.</p><a href="/">Return to the Taskitty home page</a></div></section>`);
  }
}
