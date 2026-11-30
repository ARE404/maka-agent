/*
 * Licensed to the Apache Software Foundation (ASF) under one
 * or more contributor license agreements.  See the NOTICE file
 * distributed with this work for additional information
 * regarding copyright ownership.  The ASF licenses this file
 * to you under the Apache License, Version 2.0 (the
 * "License"); you may not use this file except in compliance
 * with the License.  You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing,
 * software distributed under the License is distributed on an
 * "AS IS" BASIS, WITHOUT WARRANTIES OR CONDITIONS OF ANY
 * KIND, either express or implied.  See the License for the
 * specific language governing permissions and limitations
 * under the License.
 */

export type EnrollmentChannel = {
  id: string;
  revision: number;
  provider: string;
  enabled: boolean;
};
export type PrepareEnrollment = () => Promise<EnrollmentChannel | undefined>;
export type EnrollmentState =
  | 'idle'
  | 'loading'
  | 'waiting'
  | 'scanned'
  | 'confirmed'
  | 'expired'
  | 'cancelled'
  | 'error'
  | 'conflict'
  | 'companion_required'
  | 'unknown';
export type EnrollmentView = {
  state: EnrollmentState;
  image: string | null;
  expiresAt: number;
  busy: boolean;
};
type Transport = {
  mutate(method: 'channelQrStart' | 'channelQrCancel', input: unknown): Promise<unknown>;
  status(enrollmentId: string): Promise<unknown>;
};
type Clock = {
  now(): number;
  later(callback: () => void, delay: number): unknown;
  clear(timer: unknown): void;
};

const terminal = new Set<EnrollmentState>([
  'confirmed',
  'expired',
  'cancelled',
  'error',
  'conflict',
  'companion_required',
  'unknown',
]);
export const supportsChannelQr = (provider: string) =>
  ['wechat', 'wechat_bridge', 'whatsapp_personal', 'dingtalk', 'feishu', 'wecom', 'qq'].includes(
    provider,
  );
export const enrollmentRequiresDisabled = (provider: string) =>
  supportsChannelQr(provider) && provider !== 'wechat' && provider !== 'wechat_bridge';

const initial = (): EnrollmentView => ({
  state: 'idle',
  image: null,
  expiresAt: 0,
  busy: false,
});

function record(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function status(value: unknown): Omit<EnrollmentView, 'busy'> {
  if (
    !record(value) ||
    typeof value.state !== 'string' ||
    !['loading', 'waiting', 'scanned', ...terminal].includes(value.state) ||
    typeof value.expiresAt !== 'number' ||
    !Number.isSafeInteger(value.expiresAt) ||
    !(
      value.image === null ||
      (typeof value.image === 'string' &&
        value.image.length <= 1024 * 1024 &&
        /^data:image\/png;base64,[A-Za-z0-9+/]+=*$/u.test(value.image))
    )
  ) {
    throw new Error('Invalid enrollment status');
  }
  const state = value.state as EnrollmentState;
  return {
    state,
    expiresAt: value.expiresAt,
    image: terminal.has(state) ? null : (value.image as string | null),
  };
}

export function createWechatEnrollment(
  transport: Transport,
  changed: (view: EnrollmentView) => void,
  confirmed: () => void,
  clock: Clock = {
    now: Date.now,
    later: (callback, delay) => setTimeout(callback, delay),
    clear: (timer) => clearTimeout(timer as ReturnType<typeof setTimeout>),
  },
) {
  let generation = 0;
  let preparation = 0;
  let preparing = false;
  let alive = true;
  let channel: EnrollmentChannel | null = null;
  let session: string | null = null;
  let timer: unknown;
  let expiryTimer: unknown;
  let view = initial();
  const emit = (next: EnrollmentView) => {
    view = next;
    if (alive) changed(next);
  };
  const stopTimer = () => {
    if (timer !== undefined) clock.clear(timer);
    if (expiryTimer !== undefined) clock.clear(expiryTimer);
    timer = undefined;
    expiryTimer = undefined;
  };
  const current = (request: number) => alive && request === generation;
  const cancelSession = async (id: string) => {
    const reply = await transport.mutate('channelQrCancel', {
      enrollmentId: id,
    });
    if (!record(reply) || !['cancelled', 'confirmed'].includes(String(reply.kind)))
      throw new Error('Cancellation not confirmed');
    return reply.kind;
  };
  const expire = async (request: number, id: string) => {
    if (!current(request)) return;
    const expiryRequest = ++generation;
    stopTimer();
    emit({ ...view, state: 'expired', image: null, busy: true });
    try {
      const outcome = await cancelSession(id);
      if (!current(expiryRequest)) return;
      session = null;
      emit({ ...view, state: outcome === 'confirmed' ? 'confirmed' : 'expired', busy: false });
      if (outcome === 'confirmed') confirmed();
    } catch {
      if (current(expiryRequest)) emit({ ...view, state: 'error', image: null, busy: false });
    }
  };
  const poll = async (request: number, id: string) => {
    if (!current(request)) return;
    try {
      const next = status(await transport.status(id));
      if (!current(request)) return;
      if (!terminal.has(next.state) && clock.now() >= next.expiresAt) {
        await expire(request, id);
        return;
      }
      const completed = terminal.has(next.state);
      if (completed) {
        stopTimer();
        session = null;
      }
      emit({ ...next, busy: false });
      if (completed) {
        if (next.state === 'confirmed') confirmed();
        return;
      }
      if (expiryTimer === undefined) {
        expiryTimer = clock.later(() => {
          void expire(request, id);
        }, next.expiresAt - clock.now());
      }
      timer = clock.later(
        () => {
          timer = undefined;
          void poll(request, id);
        },
        Math.min(1000, Math.max(1, next.expiresAt - clock.now())),
      );
    } catch {
      if (current(request)) emit({ ...view, state: 'error', image: null, busy: false });
    }
  };
  const release = () => {
    const request = ++generation;
    stopTimer();
    const previous = session;
    session = null;
    if (previous)
      void cancelSession(previous).catch(() => {
        if (current(request)) emit({ ...view, state: 'error', image: null, busy: false });
      });
  };
  const canStart = () =>
    alive &&
    !!channel &&
    supportsChannelQr(channel.provider) &&
    !(enrollmentRequiresDisabled(channel.provider) && channel.enabled) &&
    !preparing &&
    view.state !== 'conflict' &&
    view.state !== 'unknown' &&
    !view.busy &&
    !session;
  const key = (value: EnrollmentChannel | null | undefined) =>
    value ? `${value.id}:${value.revision}:${value.provider}:${value.enabled}` : '';
  const select = (next: EnrollmentChannel | null | undefined) => {
    if (key(next) === key(channel)) return;
    release();
    channel = next ?? null;
    emit({ ...initial(), state: preparing ? 'loading' : 'idle', busy: preparing });
  };
  const start = async () => {
    if (!channel || !canStart()) return;
    const request = ++generation;
    const selected = channel;
    emit({ ...initial(), state: 'loading', busy: true });
    try {
      const reply = await transport.mutate('channelQrStart', {
        id: selected.id,
        expectedRevision: selected.revision,
      });
      if (
        !record(reply) ||
        reply.kind !== 'started' ||
        typeof reply.enrollmentId !== 'string' ||
        !reply.enrollmentId
      )
        throw new Error('Enrollment not started');
      if (!current(request)) {
        await cancelSession(reply.enrollmentId);
        return;
      }
      session = reply.enrollmentId;
      await poll(request, session);
    } catch (reason) {
      if (current(request))
        emit({
          ...view,
          state:
            reason instanceof Error && reason.message === 'channel_qr_conflict'
              ? 'conflict'
              : 'error',
          image: null,
          busy: false,
        });
    }
  };
  const canPrepare = (provider: string) =>
    alive &&
    supportsChannelQr(provider) &&
    !preparing &&
    !view.busy &&
    !session &&
    view.state !== 'conflict' &&
    view.state !== 'unknown';
  return {
    select,
    start,
    canPrepare,
    async prepareAndStart(prepare: PrepareEnrollment, provider: string) {
      if (!canPrepare(provider)) return;
      const request = ++preparation;
      preparing = true;
      emit({ ...initial(), state: 'loading', busy: true });
      try {
        const saved = await prepare();
        if (!alive || request !== preparation) return;
        preparing = false;
        if (!saved || (channel && key(channel) !== key(saved))) {
          emit(initial());
          return;
        }
        if (saved.enabled || saved.provider !== provider)
          throw new Error('Invalid prepared enrollment channel');
        select(saved);
        emit(initial());
        await start();
      } catch {
        if (alive && request === preparation) {
          preparing = false;
          emit({ ...initial(), state: 'error' });
        }
      }
    },
    async cancel() {
      preparation += 1;
      preparing = false;
      if (!session) {
        const state =
          view.state === 'conflict' || view.state === 'unknown' ? view.state : 'cancelled';
        release();
        emit({ ...initial(), state });
        return;
      }
      const id = session;
      const request = ++generation;
      stopTimer();
      emit({ ...view, image: null, busy: true });
      try {
        const outcome = await cancelSession(id);
        if (!current(request)) return;
        session = null;
        emit({
          ...initial(),
          state: outcome === 'confirmed' ? 'confirmed' : 'cancelled',
        });
        if (outcome === 'confirmed') confirmed();
      } catch {
        if (current(request)) emit({ ...view, state: 'error', image: null, busy: false });
      }
    },
    dispose() {
      preparation += 1;
      preparing = false;
      alive = false;
      release();
    },
    canStart,
  };
}
