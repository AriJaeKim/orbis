type Value = string | number | null;
export interface Database {
  execAsync(sql: string): Promise<void>;
  runAsync(sql: string, ...args: Value[]): Promise<unknown>;
  getAllAsync<T>(sql: string, ...args: Value[]): Promise<T[]>;
  closeAsync(): Promise<void>;
}
export interface SQLite {
  openDatabaseAsync(name: string): Promise<Database>;
  deleteDatabaseAsync(name: string): Promise<void>;
}

// Expo transactions are connection-wide. Serialize access, including reads,
// but never wait for a daemon request while holding the database queue.
export function serial() {
  let ready = Promise.resolve();
  return <T>(work: () => Promise<T>) => {
    const result = ready.then(work);
    ready = result.then(() => {}, () => {});
    return result;
  };
}

export async function transaction(db: Database, work: () => Promise<void>) {
  await db.execAsync('BEGIN IMMEDIATE');
  try {
    await work();
    await db.execAsync('COMMIT');
  } catch (error) {
    try { await db.execAsync('ROLLBACK'); }
    catch { /* SQLite may already have rolled back. Preserve the original failure. */ }
    throw error;
  }
}

export type Access = <T>(work: (db: Database) => Promise<T>) => Promise<T>;
