import { V1_CLIENT, type V1Requests } from "../generated/v1-client";
import { object } from "./panelFeedModels";
import { apiJson } from "./panelFeeds";

/// Operator override on Main. The daemon refuses it when another computer is Main.
export async function forceReleaseBacklog(id: string) {
  if (!/^[a-zA-Z0-9][a-zA-Z0-9_-]{0,63}$/.test(id)) throw new Error("Invalid backlog item");
  const body = { force: true } satisfies V1Requests["postBacklogIdRelease"];
  const result = await V1_CLIENT.postBacklogIdRelease((method, path) => apiJson(method, path, body), id);
  if (result.ok !== true || object(result.item).id !== id) throw new Error("Unconfirmed release");
  return result;
}
