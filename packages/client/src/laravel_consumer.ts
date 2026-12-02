// A CableConsumer for Laravel Rust apps that run laravel-yrby. Reverb speaks
// the Pusher protocol, where the server never sees what a client sends over
// its socket, so changes go to the app over HTTP and come back to everyone
// else through Reverb:
//
//   import Echo from "laravel-echo";
//   const echo = new Echo({ broadcaster: "reverb", ... });
//   const consumer = createLaravelConsumer({ echo });
//   new ActionCableProvider(doc, consumer, "yrby", { grant, name: "body" });
//
// Opening a document POSTs the grant to /api/yrby/open, which answers with a
// private channel and the server's SyncStep1. Each message the provider sends
// is POSTed to /api/yrby/message with Echo's socket id, so the app relays it to
// everyone but this tab; the response holds the replies for this tab (a sync
// reply or an ack). Awareness goes peer to peer as a whisper.
import type { CableConsumer, CableSubscription } from "./actioncable_provider.js";

/** The slice of a Laravel Echo instance this consumer uses. */
export interface EchoLike {
  private(channel: string): EchoChannelLike;
  leave(channel: string): void;
  socketId(): string | undefined;
  connector?: { pusher?: { connection?: { bind(event: string, callback: (states: { previous: string; current: string }) => void): void; unbind(event: string, callback?: unknown): void } } };
}

export interface EchoChannelLike {
  listen(event: string, callback: (data: unknown) => void): EchoChannelLike;
  listenForWhisper(event: string, callback: (data: unknown) => void): EchoChannelLike;
  whisper(event: string, data: unknown): EchoChannelLike;
  subscribed(callback: () => void): EchoChannelLike;
  error(callback: (error: unknown) => void): EchoChannelLike;
}

export interface LaravelConsumerOptions {
  echo: EchoLike;
  /** Where laravel-yrby's routes live. */
  endpoint?: string;
  /** Extra request headers, such as a CSRF token. */
  headers?: Record<string, string>;
  fetch?: typeof fetch;
}

interface Handlers {
  received?(message: unknown): void;
  connected?(): void;
  disconnected?(): void;
  rejected?(): void;
}

const UPDATE_EVENT = ".update";
// A change too large for one Reverb publish arrives as parts, in order.
const UPDATE_PART_EVENT = ".update-part";
const AWARENESS_WHISPER = "yrby-awareness";
const RETRY_DELAYS_MS = [500, 1_000, 2_000, 5_000, 10_000];

export function createLaravelConsumer(opts: LaravelConsumerOptions): CableConsumer {
  return {
    subscriptions: {
      create(identifier: string | object, handlers: Handlers = {}): CableSubscription {
        const params = (typeof identifier === "string" ? {} : identifier) as { grant?: string; name?: string };
        return new LaravelSubscription(opts, params.grant ?? "", params.name ?? "", handlers);
      },
    },
  };
}

class RejectedError extends Error {}

interface UpdatePart { id: string; index: number; count: number; data: string }

class LaravelSubscription implements CableSubscription {
  #channel: string | null = null;
  #echoChannel: EchoChannelLike | null = null;
  #stopped = false;
  #connected = false;
  #attempts = 0;
  #retryTimer: ReturnType<typeof setTimeout> | undefined;
  // The handshake from the open that created the channel, until Reverb
  // confirms the subscription.
  #pending: unknown = null;
  #parts = new Map<string, string[]>();
  readonly #endpoint: string;
  readonly #fetch: typeof fetch;

  constructor(
    private readonly opts: LaravelConsumerOptions,
    private readonly grant: string,
    private readonly name: string,
    private readonly handlers: Handlers,
  ) {
    this.#endpoint = (opts.endpoint ?? "/api/yrby").replace(/\/$/, "");
    this.#fetch = opts.fetch ?? fetch.bind(globalThis);
    opts.echo.connector?.pusher?.connection?.bind("state_change", this.#onStateChange);
    void this.#open();
  }

  send(data: unknown): void {
    if (this.#stopped) return;
    // A failed send is retried by the provider, which resends unacked changes.
    this.#post("message", { grant: this.grant, name: this.name, data })
      .then((replies) => {
        if (this.#stopped || !Array.isArray(replies)) return;
        for (const reply of replies) this.handlers.received?.(reply);
      })
      .catch(() => {});
  }

  whisper(data: unknown): void {
    if (this.#connected) this.#echoChannel?.whisper(AWARENESS_WHISPER, data);
  }

  unsubscribe(): void {
    if (this.#stopped) return;
    this.#stopped = true;
    clearTimeout(this.#retryTimer);
    this.opts.echo.connector?.pusher?.connection?.unbind("state_change", this.#onStateChange);
    if (this.#channel) this.opts.echo.leave(this.#channel);
  }

  #onStateChange = ({ previous, current }: { previous: string; current: string }) => {
    if (this.#stopped) return;
    if (previous === "connected" && current !== "connected" && this.#connected) {
      this.#connected = false;
      this.#parts.clear();
      this.handlers.disconnected?.();
    }
  };

  async #open(): Promise<void> {
    if (this.#stopped) return;
    let opened: { channel: string; handshake: unknown };
    try {
      opened = await this.#post("open", { grant: this.grant, name: this.name });
    } catch (error) {
      if (this.#stopped) return;
      if (error instanceof RejectedError) {
        this.#stopped = true;
        this.handlers.rejected?.();
        return;
      }
      this.#retry();
      return;
    }
    if (this.#stopped) return;
    if (this.#channel !== opened.channel) {
      if (this.#channel) this.opts.echo.leave(this.#channel);
      this.#channel = opened.channel;
      this.#echoChannel = this.opts.echo
        .private(opened.channel)
        .listen(UPDATE_EVENT, (message) => { if (!this.#stopped) this.handlers.received?.(message); })
        .listen(UPDATE_PART_EVENT, (part) => this.#part(part as UpdatePart))
        .listenForWhisper(AWARENESS_WHISPER, (message) => { if (!this.#stopped) this.handlers.received?.(message); })
        .error(() => { if (!this.#stopped) this.#retry(); });
      // Echo calls this once Reverb confirms the subscription, and again when
      // Pusher resubscribes after a reconnect. Broadcasts sent while the
      // socket was down are gone, so a resubscribe opens the document again:
      // the fresh handshake starts a sync that fills the gap.
      this.#pending = opened.handshake;
      this.#echoChannel.subscribed(() => {
        if (this.#stopped) return;
        const handshake = this.#pending;
        this.#pending = null;
        if (handshake) this.#ready(handshake);
        else void this.#open();
      });
    } else {
      this.#ready(opened.handshake);
    }
  }

  // Parts of one change share an id. A change missing a part (the socket
  // dropped mid-way) is never delivered; the sync on reconnect brings it.
  #part({ id, index, count, data }: UpdatePart): void {
    if (this.#stopped) return;
    const parts = this.#parts.get(id) ?? [];
    parts[index] = data;
    this.#parts.set(id, parts);
    if (parts.filter((p) => p !== undefined).length < count) return;
    this.#parts.delete(id);
    this.handlers.received?.({ update: parts.join("") });
  }

  #ready(handshake: unknown): void {
    if (this.#stopped || this.#connected) return;
    this.#connected = true;
    this.#attempts = 0;
    this.handlers.connected?.();
    this.handlers.received?.(handshake);
  }

  #retry(): void {
    const delay = RETRY_DELAYS_MS[Math.min(this.#attempts++, RETRY_DELAYS_MS.length - 1)];
    clearTimeout(this.#retryTimer);
    this.#retryTimer = setTimeout(() => void this.#open(), delay);
  }

  async #post(path: string, body: object): Promise<any> {
    const socket = this.opts.echo.socketId();
    const response = await this.#fetch(`${this.#endpoint}/${path}`, {
      method: "POST",
      headers: {
        "content-type": "application/json",
        accept: "application/json",
        ...(socket ? { "x-socket-id": socket } : {}),
        ...this.opts.headers,
      },
      body: JSON.stringify(body),
    });
    if (response.status === 403) throw new RejectedError("grant refused");
    if (!response.ok) throw new Error(`laravel-yrby ${path}: HTTP ${response.status}`);
    return response.json();
  }
}
