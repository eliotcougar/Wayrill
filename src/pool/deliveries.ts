import { accountRevision, type ObservedServer } from './accounts';
import { mayHaveDelivery, reserveDelivery } from './management';
import {
  completeDelivery,
  createPoolInvite,
  prepareDelivery,
  preparePublication,
  recoverDelivery,
  writeDelivery,
  type DeliveryTransition,
  type Member,
  type Publisher,
} from './publisher';
import { LIMITS } from '../limits';

type DeliveryAction =
  { kind: 'publish'; servers: readonly ObservedServer[] } | { kind: 'withdraw' | 'rotate' };

type Delivery = { member: Member; transition: DeliveryTransition; text: string | null };

function removal(kind: 'rotate' | 'withdraw', before: string | null): DeliveryTransition {
  return kind === 'rotate'
    ? { phase: 'rotating', before, invite: createPoolInvite() }
    : { phase: 'withdrawing', before };
}

async function prepare(pool: Publisher, member: Member, action: DeliveryAction): Promise<Delivery> {
  if (action.kind === 'publish') {
    const reserved = reserveDelivery(member);
    const publication = await preparePublication(
      reserved,
      prepareDelivery(pool, member, action.servers),
      accountRevision(action.servers, member.accounts),
    );
    return { member: { ...reserved, deliveryChanged: false }, ...publication };
  }
  return { member, transition: removal(action.kind, member.publishedDigest ?? null), text: null };
}

// The workspace has one writer. Commit every intent before exposing any of its
// files, then checkpoint successful replacements together. A failed workspace
// save stops the operation; a file conflict belongs only to its recipient.
export async function changeDeliveries(
  pool: Publisher,
  selected: readonly Member[],
  action: DeliveryAction | { kind: 'recover' },
  save: (pool: Publisher) => Promise<void>,
) {
  const ids = new Set(selected.map((item) => item.id));
  const failures: { member: Member; reason: unknown }[] = [];
  const changes = new Map<string, Member>();
  const batch: Delivery[] = [];
  let bytes = 0;
  let completed = 0;

  async function checkpoint() {
    if (!changes.size) return;
    const next = { ...pool, members: pool.members.map((item) => changes.get(item.id) ?? item) };
    await save(next);
    pool = next;
    changes.clear();
  }

  async function flush() {
    await checkpoint();
    for (const { member, transition, text } of batch) {
      try {
        await writeDelivery(pool, member, text, transition.before);
        changes.set(member.id, completeDelivery(member, transition));
        completed++;
      } catch (reason) {
        failures.push({ member, reason });
      }
    }
    await checkpoint();
    batch.length = 0;
    bytes = 0;
  }

  for (const original of pool.members) {
    if (!ids.has(original.id)) continue;
    if (action.kind === 'withdraw' && !mayHaveDelivery(original)) continue;
    let delivery: Delivery;
    try {
      const member = await recoverDelivery(
        pool,
        original,
        action.kind === 'recover' ? 'check' : 'change',
      );
      if (member !== original) changes.set(member.id, member);
      // Retrying an interrupted key rotation must keep the already reserved key.
      if (
        action.kind === 'recover' ||
        (action.kind === 'rotate' && original.deliveryTransition?.phase === 'rotating')
      ) {
        completed++;
        continue;
      }
      if (action.kind !== 'publish' && !mayHaveDelivery(member)) {
        // Recovery may just have rotated the key. There is no file left to
        // remove, but Withdraw must still exclude the user from Publish pending.
        changes.set(member.id, completeDelivery(member, removal(action.kind, null)));
        completed++;
        continue;
      }
      delivery = await prepare(pool, member, action);
    } catch (reason) {
      failures.push({ member: original, reason });
      continue;
    }
    // Envelopes contain only ASCII (hex and Base64). Bound retained ciphertext
    // even when a single configuration approaches the per-file limit.
    const size = delivery.text?.length ?? 0;
    if (bytes + size > LIMITS.configBytes) await flush();
    const { member, transition } = delivery;
    changes.set(member.id, { ...member, deliveryTransition: transition });
    batch.push(delivery);
    bytes += size;
    if (batch.length === 16) await flush();
  }
  await flush();
  return { pool, completed, failures };
}
