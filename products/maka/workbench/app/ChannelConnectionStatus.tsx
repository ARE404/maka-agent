import { cleanup, effect, inputAction, signal } from 'nsh';
import type { Host } from './host';
import type { ChannelAccount } from './channelSettingsModel';
import {
  channelNextStep,
  createChannelConnection,
  type ChannelConnectionResult,
  type ChannelConnectionView,
} from './channelConnectionState';
import { SettingsButton, SettingsLede, SettingsRow, SettingsSection } from './SettingsPage';
import { settingsValue } from './settingsOperations';
import { tr, type MessageKey } from './locale';

const nextSteps = {
  credentials: 'Add credentials or finish QR linking, then save this account.',
  approve: 'Review the sender and conversation below, then approve only the owner you recognize.',
  enable: 'Enable and save this account when ready. Testing does not enable it.',
  send: 'Send a message from the intended owner in the provider app, then refresh sender requests here.',
  wait: 'Wait for the channel to start, then refresh its status.',
  repair: 'Check the channel configuration and Host status, then test again.',
} satisfies Record<string, MessageKey>;

const proofs = {
  telegram_bot_identity: 'Telegram bot identity verified.',
  slack_bot_identity:
    'Slack bot token verified. The app token and receive permissions are not tested.',
  discord_bot_identity: 'Discord bot identity verified.',
  dingtalk_access_token: 'DingTalk access token verified.',
  feishu_tenant_token: 'Feishu/Lark tenant token verified.',
  qq_access_token: 'QQ access token verified.',
  wecom_authenticated_socket: 'WeCom authenticated socket verified.',
} satisfies Record<Extract<ChannelConnectionResult, { kind: 'verified' }>['proof'], MessageKey>;

const failures = {
  credentials_missing: 'Save credentials or finish QR linking before testing this account.',
  invalid_configuration:
    'The saved channel configuration is invalid. Review it before testing again.',
  authentication_rejected:
    'The provider rejected these credentials. Replace them and save before retrying.',
  provider_rejected:
    'The provider rejected the connection test. Check the account permissions and configuration.',
  rate_limited: 'The provider rate-limited the test. Wait before trying again.',
  transport: 'Could not reach the provider. Check the Host network and try again.',
  timeout: 'The connection test timed out. Check the Host network and try again.',
  invalid_response: 'The provider returned an unexpected response. Try again later.',
} satisfies Record<Extract<ChannelConnectionResult, { kind: 'failed' }>['reason'], MessageKey>;

export function ChannelConnectionStatus(props: {
  host: Host;
  channel?: ChannelAccount | null;
  disabled: boolean;
  onRefresh(): Promise<unknown> | void;
  onMutationSettled(): Promise<void>;
}) {
  const view = signal<ChannelConnectionView>({ activity: null, result: null, error: null });
  const controller = createChannelConnection(
    {
      test: async (input) => {
        const settled = props.onMutationSettled;
        try {
          return settingsValue((await props.host.testChannelConnection(input)).reply);
        } finally {
          await settled();
        }
      },
      refresh: async () => props.onRefresh(),
      disabled: () => props.disabled,
    },
    (next) => view.set(next),
  );
  effect(() => controller.select(props.channel, props.host));
  cleanup(controller.dispose);
  const pending = () => props.channel?.pairings.filter((pairing) => !pairing.approved) ?? [];
  const status = () => {
    const channel = props.channel;
    if (!channel) return tr('Unknown');
    if (!channel.enabled) return tr('Disabled');
    if (channel.status === 'running')
      return channel.pairings.length ? tr('Running') : tr('Running — awaiting sender');
    if (channel.status === 'pairing_required') return tr('Awaiting owner pairing');
    if (channel.status === 'starting') return tr('Starting');
    if (channel.status === 'reconnecting') return tr('Reconnecting');
    if (channel.status === 'credentials_required') return tr('Credentials required');
    if (channel.status === 'companion_required') return tr('WhatsApp companion required');
    if (channel.status === 'storage_unavailable') return tr('Storage unavailable');
    if (channel.status === 'delivery_blocked') return tr('Delivery blocked');
    if (channel.status === 'stopped') return tr('Stopped');
    return tr('Unknown');
  };
  const resultText = () => {
    const result = view().result;
    if (!result) return '';
    if (result.kind === 'verified') return tr(proofs[result.proof]);
    if (result.kind === 'unsupported')
      return result.reason === 'receiver_active'
        ? tr(
            'The receiver is already active. A separate test would interrupt it; verify receiving a message instead.',
          )
        : tr(
            'This provider does not support a standalone connection test. Verify receiving a message instead.',
          );
    if (result.kind === 'conflict')
      return tr('Channel settings changed. Discard the draft and refresh before trying again.');
    if (result.kind === 'rejected')
      return tr('The host rejected this channel change. Refresh and check the account fields.');
    return tr(failures[result.reason]);
  };
  return (
    <If when={props.channel}>
      <SettingsSection title={tr('Connection status')}>
        <SettingsRow
          label={status()}
          trailing={
            <>
              <SettingsButton
                label={
                  view().activity === 'testing' ? tr('Testing connection…') : tr('Test connection')
                }
                disabled={props.disabled || view().activity !== null}
                onPress={inputAction(controller.test, controller.action())}
              />
              <SettingsButton
                label={view().activity === 'refreshing' ? tr('Refreshing…') : tr('Refresh')}
                disabled={props.disabled || view().activity !== null}
                onPress={inputAction(controller.refresh, controller.action())}
              />
            </>
          }
        />
        <If when={view().result}>
          <SettingsRow
            label={resultText()}
            tone={view().result?.kind === 'failed' ? 'danger' : undefined}
          />
        </If>
        <If when={view().result?.kind === 'verified'}>
          <SettingsRow
            label={tr('Message delivery and sender approval are not tested.')}
            tone="muted"
          />
        </If>
        <If when={view().error}>
          <SettingsRow
            tone="danger"
            label={
              view().error === 'refresh'
                ? tr('Could not refresh channel status. Try again.')
                : tr(
                    'Could not complete the connection test. Check Host availability and pending settings operations before retrying.',
                  )
            }
          />
        </If>
        <SettingsRow
          label={tr('Next step')}
          description={props.channel ? tr(nextSteps[channelNextStep(props.channel)]) : ''}
        />
        <SettingsRow
          label={tr('Pending sender approval')}
          description={
            pending().length
              ? tr('{count} sender requests await your approval.', { count: pending().length })
              : tr('No pending sender requests.')
          }
        />
      </SettingsSection>
      <SettingsLede>
        {tr(
          'Testing uses the saved account. It does not enable the channel, send messages, or approve senders.',
        )}
      </SettingsLede>
    </If>
  );
}
