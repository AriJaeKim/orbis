import { useSyncExternalStore } from 'react';
import { View } from 'react-native';
import type { ThreadOutbox } from '../screens/threadOutbox';
import { Button, Card, Copy, styles } from '../ui';
import { deliveryRows, STATUS_LABELS } from './deliveryRows';

export function DeliveryList({ outbox, live }: { outbox: ThreadOutbox; live: boolean }) {
  const state = useSyncExternalStore(outbox.subscribe, outbox.snapshot);
  return <>{deliveryRows(state, live).map(row => <Card key={row.id} title={'You · ' + STATUS_LABELS[row.status]}>
    <Copy>{row.text}</Copy>
    <Copy tone={row.status === 'failed' ? 'error' : 'muted'}>{row.detail}</Copy>
    {(row.canRetry || row.canCancel || row.canDismiss) && <View style={styles.row}>
      {row.canRetry && <Button label={row.status === 'failed' ? 'Retry' : 'Send now'}
        onPress={() => row.status === 'failed' ? void outbox.retry(row.id) : outbox.resume()} />}
      {row.status === 'failed' && <Button label="Copy text to draft" disabled={!!state.draft}
        onPress={() => outbox.copyToDraft(row.id)} />}
      {row.canCancel && <Button label="Cancel" onPress={() => void outbox.cancel(row.id)} />}
      {row.canDismiss && <Button label="Dismiss" onPress={() => outbox.dismiss(row.id)} />}
    </View>}
  </Card>)}</>;
}

/** Messages whose thread the host no longer lists. They still need a way out. */
export function UnlistedDeliveries({ outbox, live }: { outbox: ThreadOutbox; live: boolean }) {
  const state = useSyncExternalStore(outbox.subscribe, outbox.snapshot);
  if (!deliveryRows(state, live).length) return null;
  return <Card title={'Unlisted thread · ' + outbox.threadId}>
    <DeliveryList outbox={outbox} live={live} />
  </Card>;
}
