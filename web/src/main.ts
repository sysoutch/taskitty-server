import { ServiceApi } from "./api";
import { renderBackstage } from "./backstage";
import { renderPublicBoard, renderPublicHome } from "./public";
import { activeToken } from "./session";
import "./styles/tokens.css";
import "./styles/base.css";
import "./styles/site.css";
import "./styles/board.css";
import "./styles/backstage.css";

const root = document.querySelector<HTMLDivElement>("#app");
if (!root) throw new Error("Taskitty app root is missing");

const api = new ServiceApi(activeToken);
const query = new URLSearchParams(location.search);

if (location.pathname === "/backstage" || query.has("backstage")) {
  void renderBackstage(root, api);
} else {
  const boardId = query.get("board");
  void (boardId ? renderPublicBoard(root, api, boardId) : renderPublicHome(root, api));
}
