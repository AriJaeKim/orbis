import { type Connection, validateConnection, validateServerUrl } from '../api/connection';
import type { HostInput, HostProfile } from '../storage/types';

export type HostDraft = HostInput;
export const emptyDraft: HostDraft = { name: '', url: '', token: '', allowPrivateHttp: false };
export const draftFrom = ({ name, url, allowPrivateHttp }: HostProfile): HostDraft =>
  ({ name, url, allowPrivateHttp, token: '' });

export type EditPlan = Readonly<{ changes: Partial<HostInput>; warning?: string }>;

/**
 * Checks an edit before anything is written. `unsent` is the exact count for the
 * active host and undefined for any other host, whose outbox is not open.
 */
export function planEdit(host: HostProfile, draft: HostDraft, unsent?: number): EditPlan {
  const name = draft.name.trim();
  if (!name) throw new Error('Enter a host name.');
  const { allowPrivateHttp, token } = draft;
  const url = validateServerUrl(draft.url, allowPrivateHttp);
  if (token) validateConnection({ serverUrl: url, token, allowPrivateHttp });
  const changes = { name, url, allowPrivateHttp, ...(token && { token }) };
  if (url === host.url) return { changes };
  if (!token) throw new Error('Enter the token for the new address.');
  if (unsent === 0) return { changes };
  const subject = unsent === undefined ? 'Any unsent messages for this host'
    : unsent === 1 ? '1 unsent message' : unsent + ' unsent messages';
  return { changes, warning: subject + ' will be held. Nothing is sent to ' + url + ' until you confirm it.' };
}

export function deleteWarning(host: HostProfile, unsent?: number): string {
  const lost = unsent === undefined ? ' and any unsent messages'
    : unsent === 0 ? '' : unsent === 1 ? ' and 1 unsent message' : ' and ' + unsent + ' unsent messages';
  return 'This deletes the token, saved conversations' + lost + ' for ' + host.name
    + ' (' + host.url + ') from this device. The daemon is not changed.';
}

/** The connection a test should use. A saved token never goes to a different address. */
export async function testTarget(draft: HostDraft, host: HostProfile | undefined, active: boolean,
  loadSaved: () => Promise<Connection | null>): Promise<Connection> {
  const serverUrl = validateServerUrl(draft.url, draft.allowPrivateHttp);
  if (draft.token) return validateConnection({ serverUrl, token: draft.token, allowPrivateHttp: draft.allowPrivateHttp });
  if (!host || serverUrl !== host.url) throw new Error('Enter the token for this address.');
  const saved = active ? await loadSaved() : null;
  if (saved?.serverUrl !== serverUrl) throw new Error('Enter the token to test a host that is not active.');
  return { ...saved, allowPrivateHttp: draft.allowPrivateHttp };
}
