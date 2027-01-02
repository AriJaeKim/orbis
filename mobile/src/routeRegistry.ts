import { InvalidDaemonResponse, parseBacklog } from './api/contracts';
import type { DaemonClient } from './api/daemonClient';
import { unauthorized } from './api/hostSession';
import { V1_CLIENT, V1_ROUTES } from './generated/v1-client';

export const tabs = ['Now', 'Chat', 'Work', 'System'] as const;
export type Destination = typeof tabs[number];
export function restoreDestination(name: string | null): Destination {
  switch (name) {
    case 'Home': case 'Approvals': return 'Now';
    case 'Console': case 'Chats': return 'Chat';
    case 'Fleet': case 'Usage': case 'Monitor': case 'Settings': return 'System';
    default: return tabs.find(tab => tab === name) ?? 'Now';
  }
}

type Row = Record<string, unknown>;
function records(value: unknown): Row[] {
  if (!Array.isArray(value) || value.some(row => !row || typeof row !== 'object' || Array.isArray(row))) {
    throw new InvalidDaemonResponse();
  }
  return value;
}
const text = (value: unknown) => typeof value === 'string' ? value : '';
const labels = (value: unknown, key: string) => records(value ?? []).map(row => text(row[key])).filter(Boolean);

const repoLeaf = (value: string) => value.trim().toLowerCase().replace(/[\\/]+$/, '').split(/[\\/]/).pop() ?? '';

export function projectsFrom(value: unknown) {
  const projects = records(value).flatMap(row => {
    const id = text(row.id);
    if (!id || !text(row.name) || row.archived === true) return [];
    return [{
      repoKeys: new Set([
        id, text(row.workspace),
        ...text(row.repoTag).split(/[·|,;]/).filter(tag => !/^(workspace|active threads)$/i.test(tag.trim())),
        ...(Array.isArray(row.matchTerms) ? row.matchTerms.map(text) : []),
        ...text(row.name).split(/[/·|()]/).filter(part => part.trim().length >= 3),
      ].map(repoLeaf).filter(Boolean)),
      id, name: text(row.name), goal: text(row.goal), pinned: row.pinnedOverview === true,
      thread: text(row.orchestrator_thread_id) || text(row.mainThreadId),
      lanes: records(row.threads ?? []).flatMap(t => {
        const lane = text(t.thread_id) || text(t.id);
        return !lane || t.archived || t.deleted ? [] : [{ id: lane, title: text(t.title) || text(t.name) || lane }];
      }),
      milestones: labels(row.timeline, 'title'), docs: labels(row.docs, 'title'), rules: labels(row.rules, 'text'),
    }];
  });
  // Match the daemon's unique repository rule. Ambiguous rows stay in All projects.
  const counts = new Map<string, number>();
  for (const project of projects) {
    for (const key of project.repoKeys) counts.set(key, (counts.get(key) ?? 0) + 1);
  }
  return projects.map(project => ({
    ...project, repoKeys: [...project.repoKeys].filter(key => counts.get(key) === 1),
  }));
}

export function workFrom(data: Row) {
  const rows = records(data.items);
  const backlog = parseBacklog(data);
  return { ...backlog, items: backlog.items.map((item, i) => ({ ...item, projectId: text(rows[i].project_id) })) };
}
// The daemon serializes the project_id alias as repo. Explicit IDs take priority when present.
export function scoped<T extends { projectId: string; repo: string }>(items: T[], id: string, keys = [repoLeaf(id)]) {
  return id ? items.filter(item => item.projectId ? item.projectId === id : keys.includes(repoLeaf(item.repo))) : items;
}

// Read-only projections missing from the mobile summary client. They go through the active
// session's client, which holds its device key. Discard both late starts and replies.
export function destinationReads(client: Pick<DaemonClient, 'fetchRecord'>, current: () => boolean) {
  const failed = () => new Error('Could not read this host. Refresh to retry.');
  async function read(path: string, signal: AbortSignal): Promise<Row> {
    if (!current() || signal.aborted) throw new Error('Host changed.');
    let data: Row;
    try { data = await client.fetchRecord(path, signal); }
    catch (error) {
      // A rejected token needs a new one. Refreshing will not help.
      if (unauthorized(error)) throw error;
      throw failed();
    }
    if (!current() || signal.aborted) throw failed();
    return data;
  }
  return {
    projects: async (signal: AbortSignal) => projectsFrom((await read(V1_ROUTES.getProjects, signal)).projects),
    decisions: async (signal: AbortSignal) => {
      const data = await read(V1_ROUTES.getRuntimeRequests, signal);
      if (data.ok !== true) throw new InvalidDaemonResponse();
      return records(data.requests).filter(row => row.state === 'waiting_for_input').length;
    },
    jobs: async (signal: AbortSignal) => {
      const data = await read(V1_ROUTES.getDelegates, signal);
      return records(data.delegates).filter(row => row.state === 'working' || row.state === 'starting').length;
    },
    backlog: async (signal: AbortSignal) => workFrom(await read(V1_ROUTES.getBacklog + '?limit=100', signal)),
    memory: async (id: string, signal: AbortSignal) => {
      const data = await V1_CLIENT.getProjectsProjectIdMemory((_, path) => read(path, signal), id);
      return records(data.memories)
        .filter(row => row.project_id === id).map(row => text(row.content)).filter(Boolean);
    },
  };
}
export type DestinationReads = ReturnType<typeof destinationReads>;
