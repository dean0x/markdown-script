/**
 * Live pages on Node.js: `read`, `Engine` and their errors. The native addon does the
 * work, each call on a thread of its own. There is no WASM form of it.
 */

import { createRequire } from 'node:module';
import { makeShapeError } from './backend/contract.js';
import { isMdsError } from './types.js';
import type { LiveQuestion, MdsError, Reading, ReadOptions, WaitOptions } from './types.js';
import { assertKnownKeys, invalidOptions, snapshotAnswers } from './util/options.js';

/** The `timeoutMs` of `Engine.wait` with none given. */
const DEFAULT_WAIT_MS = 60_000;

/** `MDS_BACKEND=wasm` turns the native addon off, here as for `compile`. */
const WASM_FORCED = process.env['MDS_BACKEND'] === 'wasm';

/** A call of the addon: its promise, and the function that ends its thread. */
interface NativeCall {
  done: Promise<unknown>;
  cancel(): void;
}

interface NativeEngine {
  read(page: string, ask: Record<string, string> | undefined): NativeCall;
  wait(
    page: string,
    ask: Record<string, string> | undefined,
    seen: string | undefined,
    timeoutMs: number,
  ): NativeCall;
  close(): Promise<void>;
}

interface LiveAddon {
  read(path: string, ask: Record<string, string> | undefined): NativeCall;
  Engine: { open(folder: string): Promise<NativeEngine> };
}

// ---------------------------------------------------------------------------
// The errors
// ---------------------------------------------------------------------------

/** What an error of a page state says. */
interface State {
  /** The short text of the page that says why. It is not a page to use. */
  text: string;
  /** The version of this state: the next `seen`. */
  version: string;
}

/** A live page has no answer now, or its first text did not come in time. */
export class NoAnswerError extends Error implements MdsError {
  readonly code = 'mds::no_answer';
  readonly text: string | null;
  readonly version: string | null;

  constructor(message: string, state: { text: string | null; version: string | null }) {
    super(message);
    this.name = 'NoAnswerError';
    this.text = state.text;
    this.version = state.version;
  }
}

/**
 * A live page waits for a person. `reason` is `yes` when the owner of the computer gave
 * no yes for what the page sends, `start` when the run of its folder does not permit the
 * page, and `secret` when a secret that the page sends is not set. For the last two, `why`
 * says more: for a secret, with the command that a person runs.
 */
export class NeedsYesError extends Error implements MdsError {
  readonly code = 'mds::needs_yes';
  readonly reason: 'yes' | 'start' | 'secret';
  readonly why: string | null;
  readonly text: string;
  readonly version: string;

  constructor(message: string, state: State & { reason: 'yes' | 'start' | 'secret'; why: string | null }) {
    super(message);
    this.name = 'NeedsYesError';
    this.reason = state.reason;
    this.why = state.why;
    this.text = state.text;
    this.version = state.version;
  }
}

/** A question of a live page has no answer, or a wrong one. */
export class NeedsValueError extends Error implements MdsError {
  readonly code = 'mds::needs_value';
  readonly title: string;
  readonly questions: LiveQuestion[];
  /** Which answer is missing, wrong or not known. */
  readonly why: string | null;
  /** The page of the list, when the page that was read is an answer that left it. */
  readonly list: string | null;
  readonly text: string;
  readonly version: string;

  constructor(
    message: string,
    state: State & {
      title: string;
      questions: LiveQuestion[];
      why: string | null;
      list: string | null;
    },
  ) {
    super(message);
    this.name = 'NeedsValueError';
    this.title = state.title;
    this.questions = state.questions;
    this.why = state.why;
    this.list = state.list;
    this.text = state.text;
    this.version = state.version;
  }
}

// ---------------------------------------------------------------------------
// The addon and its results
// ---------------------------------------------------------------------------

function noAddon(why: string, cause?: unknown): Error {
  const error = new Error(
    `@mdscript/mds: read and Engine need the native addon @mdscript/mds-napi, ${why}; ` +
      'compile works without it',
    cause === undefined ? undefined : { cause },
  ) as Error & { code: string };
  error.code = 'mds::no_addon';
  return error;
}

function loadAddon(): LiveAddon {
  if (WASM_FORCED) throw noAddon('and MDS_BACKEND=wasm turns it off');
  let addon: Partial<LiveAddon>;
  try {
    addon = createRequire(import.meta.url)('@mdscript/mds-napi') as Partial<LiveAddon>;
  } catch (cause) {
    throw noAddon('which did not load', cause);
  }
  if (typeof addon.read !== 'function' || typeof addon.Engine?.open !== 'function') {
    throw noAddon('and the installed version of it is too old');
  }
  return addon as LiveAddon;
}

type Fields = Record<string, unknown>;

function isObject(value: unknown): value is Fields {
  return typeof value === 'object' && value !== null;
}

const isText = (value: unknown): value is string => typeof value === 'string';
const isTextOrNull = (value: unknown): value is string | null => value === null || isText(value);

function asReading(value: unknown): Reading {
  if (
    !isObject(value) ||
    !isText(value['text']) ||
    (value['state'] !== 'now' && value['state'] !== 'old') ||
    !isTextOrNull(value['end']) ||
    !isText(value['version'])
  ) {
    throw makeShapeError('reading', 'a field is missing or of another type');
  }
  return value as unknown as Reading;
}

function isQuestion(value: unknown): value is LiveQuestion {
  return (
    isObject(value) &&
    isText(value['name']) &&
    (value['kind'] === 'text' || value['kind'] === 'list' || value['kind'] === 'pending') &&
    Array.isArray(value['choices']) &&
    Array.isArray(value['uses']) &&
    Number.isInteger(value['moreUses'])
  );
}

/** The error of the addon as its class, for the three states of a page. */
function typed(error: unknown): unknown {
  if (!isMdsError(error)) return error;
  const { code, message } = error;
  const fields = error as unknown as Fields;
  const { text, version, reason, why, title, questions, list } = fields;
  const wrong = () => makeShapeError('readError', `the attributes of ${code} are not as expected`);
  if (code === 'mds::no_answer') {
    if (!isTextOrNull(text) || !isTextOrNull(version)) return wrong();
    return new NoAnswerError(message, { text, version });
  }
  if (code !== 'mds::needs_yes' && code !== 'mds::needs_value') return error;
  if (!isText(text) || !isText(version) || !isTextOrNull(why)) return wrong();
  if (code === 'mds::needs_yes') {
    if (reason !== 'yes' && reason !== 'start' && reason !== 'secret') return wrong();
    return new NeedsYesError(message, { reason, why, text, version });
  }
  if (!isText(title) || !isTextOrNull(list)) return wrong();
  if (!Array.isArray(questions) || !questions.every(isQuestion)) return wrong();
  return new NeedsValueError(message, { title, questions, why, list, text, version });
}

// ---------------------------------------------------------------------------
// Arguments and one call
// ---------------------------------------------------------------------------

function textOf(value: unknown, what: string): string {
  if (!isText(value)) throw invalidOptions(`${what} must be a string`);
  return value;
}

/** The options of a call as they are now. */
function checked(options: unknown): {
  ask: Record<string, string> | undefined;
  signal: AbortSignal | undefined;
  given: WaitOptions;
} {
  if (options !== undefined && !isObject(options)) {
    throw invalidOptions('options must be an object');
  }
  const given: WaitOptions = options ?? {};
  const { ask, signal } = given;
  if (signal !== undefined && !(signal instanceof AbortSignal)) {
    throw invalidOptions('options.signal must be an AbortSignal');
  }
  // A copy, so that a later change of the caller's map does not reach the call. The
  // addon checks the map itself.
  return { ask: ask == null ? undefined : snapshotAnswers({ ask }).ask!, signal, given };
}

/** One call of the addon that an abort of `signal` ends. */
function run<T>(
  signal: AbortSignal | undefined,
  start: () => NativeCall,
  take: (value: unknown) => T,
): Promise<T> {
  // Already aborted: nothing starts.
  if (signal?.aborted) return Promise.reject(signal.reason);
  const call = start();
  const done = call.done.then(take, (error: unknown) => {
    throw typed(error);
  });
  if (signal === undefined) return done;
  return new Promise<T>((resolve, reject) => {
    const abort = (): void => {
      call.cancel();
      reject(signal.reason);
    };
    signal.addEventListener('abort', abort, { once: true });
    // After an abort, the result of the call settles nothing.
    void done
      .then(resolve, reject)
      .finally(() => signal.removeEventListener('abort', abort));
  });
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/**
 * The page of `path`, a template or a page file of a live folder. Each call opens an
 * engine, reads and closes it: for many reads, use `Engine.open`. It needs no `init()`.
 *
 * An unknown option key throws before this function returns a promise.
 */
export function read(path: string, options?: ReadOptions): Promise<Reading> {
  if (isObject(options)) assertKnownKeys(options, 'read');
  return (async () => {
    const { ask, signal } = checked(options);
    const file = textOf(path, 'path');
    return run(signal, () => loadAddon().read(file, ask), asReading);
  })();
}

/** Only `Engine.open` has it, so no other code makes an engine. */
const OPENED = Symbol('opened');

/**
 * A reader of the pages of one live folder, for many reads and for waits. Make one with
 * `await Engine.open(folder)`, and close it. It needs no `init()`.
 */
export class Engine {
  readonly #native: NativeEngine;

  private constructor(opened: symbol, native: NativeEngine) {
    if (opened !== OPENED) throw new TypeError('use await Engine.open(folder)');
    this.#native = native;
  }

  /** An engine of the live folder `folder`: one that `mds start` kept, or one that has `_templates`. */
  static async open(folder: string): Promise<Engine> {
    const native = await loadAddon().Engine.open(textOf(folder, 'folder'));
    return new Engine(OPENED, native);
  }

  /**
   * The page `page` now, as the folder shows it (`ops/deploy.md`).
   *
   * An unknown option key throws before this method returns a promise.
   */
  read(page: string, options?: ReadOptions): Promise<Reading> {
    if (isObject(options)) assertKnownKeys(options, 'read');
    return (async () => {
      const { ask, signal } = checked(options);
      const name = textOf(page, 'page');
      return run(signal, () => this.#native.read(name, ask), asReading);
    })();
  }

  /**
   * The page when it has a version other than `seen`; `null` when nothing changed in
   * `timeoutMs` milliseconds.
   *
   * An unknown option key throws before this method returns a promise.
   */
  wait(page: string, options?: WaitOptions): Promise<Reading | null> {
    if (isObject(options)) assertKnownKeys(options, 'wait');
    return (async () => {
      const { ask, signal, given } = checked(options);
      const name = textOf(page, 'page');
      const seen = given.seen == null ? undefined : textOf(given.seen, 'options.seen');
      const timeoutMs = given.timeoutMs === undefined ? DEFAULT_WAIT_MS : given.timeoutMs;
      if (!Number.isFinite(timeoutMs) || timeoutMs < 0) {
        throw invalidOptions('options.timeoutMs must be a finite number of 0 or more');
      }
      return run(
        signal,
        () => this.#native.wait(name, ask, seen, timeoutMs),
        (value) => (value === null ? null : asReading(value)),
      );
    })();
  }

  /**
   * End each thread of the engine. The promise resolves when they have ended: a request
   * that runs is waited for, at most until its time limit. A second close is no error.
   */
  close(): Promise<void> {
    return this.#native.close();
  }
}
