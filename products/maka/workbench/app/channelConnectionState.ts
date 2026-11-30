import type { ChannelAccount } from './channelSettingsModel';

export const connectionProofs = [
  'telegram_bot_identity',
  'slack_bot_identity',
  'discord_bot_identity',
  'dingtalk_access_token',
  'feishu_tenant_token',
  'qq_access_token',
  'wecom_authenticated_socket',
] as const;
export const connectionFailures = [
  'credentials_missing',
  'invalid_configuration',
  'authentication_rejected',
  'provider_rejected',
  'rate_limited',
  'transport',
  'timeout',
  'invalid_response',
] as const;
export type ChannelConnectionResult =
  | { kind: 'verified'; proof: (typeof connectionProofs)[number] }
  | { kind: 'unsupported'; reason: 'receiver_active' | 'no_safe_probe' }
  | { kind: 'failed'; reason: (typeof connectionFailures)[number] }
  | { kind: 'conflict' }
  | { kind: 'rejected' };

export type ChannelConnectionView = {
  activity: 'testing' | 'refreshing' | null;
  result: ChannelConnectionResult | null;
  error: 'test' | 'refresh' | null;
};

type Transport = {
  test(input: { id: string; expectedRevision: number }): Promise<unknown>;
  refresh(): Promise<unknown>;
  disabled(): boolean;
};

function parseResult(
  value: unknown,
  selected: Pick<ChannelAccount, 'id' | 'revision'>,
): ChannelConnectionResult {
  if (typeof value !== 'object' || value === null) throw new Error('Invalid connection result');
  const result = value as Record<string, unknown>;
  if (result.kind === 'conflict' || result.kind === 'rejected') return { kind: result.kind };
  if (
    result.kind !== 'tested' ||
    result.id !== selected.id ||
    result.revision !== selected.revision
  )
    throw new Error('Connection result does not match the saved account');
  if (typeof result.outcome !== 'object' || result.outcome === null)
    throw new Error('Invalid connection outcome');
  const outcome = result.outcome as Record<string, unknown>;
  if (outcome.kind === 'verified' && connectionProofs.some((proof) => proof === outcome.proof))
    return { kind: 'verified', proof: outcome.proof as (typeof connectionProofs)[number] };
  if (outcome.kind === 'failed' && connectionFailures.some((reason) => reason === outcome.reason))
    return { kind: 'failed', reason: outcome.reason as (typeof connectionFailures)[number] };
  if (
    outcome.kind === 'unsupported' &&
    (outcome.reason === 'receiver_active' || outcome.reason === 'no_safe_probe')
  )
    return { kind: 'unsupported', reason: outcome.reason };
  throw new Error('Invalid connection result');
}

export function channelNextStep(channel: ChannelAccount) {
  if (!channel.credentialConfigured || channel.status === 'credentials_required')
    return 'credentials';
  if (channel.pairings.some((pairing) => !pairing.approved)) return 'approve';
  if (!channel.enabled) return 'enable';
  if (channel.status === 'running' || channel.status === 'pairing_required') return 'send';
  if (channel.status === 'starting' || channel.status === 'reconnecting') return 'wait';
  return 'repair';
}

export function createChannelConnection(
  transport: Transport,
  changed: (view: ChannelConnectionView) => void,
) {
  let channel: ChannelAccount | null = null;
  let identity = '';
  let source: unknown;
  let generation = 0;
  let alive = true;
  let view: ChannelConnectionView = { activity: null, result: null, error: null };
  const publish = (next: ChannelConnectionView) => {
    view = next;
    changed(view);
  };
  const current = (request: number) => alive && request === generation;
  const available = (request: number) =>
    current(request) && channel !== null && view.activity === null && !transport.disabled();
  return {
    select(next: ChannelAccount | null | undefined, nextSource?: unknown) {
      if (!alive) return;
      const key = next
        ? JSON.stringify([next.id, next.revision, next.provider, next.installationId])
        : '';
      channel = next ?? null;
      if (key === identity && source === nextSource) return;
      identity = key;
      source = nextSource;
      generation += 1;
      publish({ activity: null, result: null, error: null });
    },
    action: () => generation,
    async test(request: number) {
      if (!available(request)) return;
      const selected = { id: channel!.id, revision: channel!.revision };
      publish({ activity: 'testing', result: null, error: null });
      try {
        const result = parseResult(
          await transport.test({ id: selected.id, expectedRevision: selected.revision }),
          selected,
        );
        if (current(request)) publish({ activity: null, result, error: null });
      } catch {
        if (current(request)) publish({ activity: null, result: null, error: 'test' });
      }
    },
    async refresh(request: number) {
      if (!available(request)) return;
      publish({ ...view, activity: 'refreshing', error: null });
      try {
        await transport.refresh();
        if (current(request)) publish({ ...view, activity: null });
      } catch {
        if (current(request)) publish({ ...view, activity: null, error: 'refresh' });
      }
    },
    dispose() {
      alive = false;
      generation += 1;
    },
  };
}
