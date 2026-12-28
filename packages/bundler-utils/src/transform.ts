import { dirname } from 'node:path';
import type { BuildMode, MdsApi, MdsPluginOptions, TransformResult } from './types.js';
import { shouldTransform as checkTransform } from './frontmatter.js';
import { LazyInit } from './lazy-init.js';
import { findProjectRoot, toAbsoluteDependency, toRootRelativePosix } from './project-root.js';

// Characters that must be escaped inside a JS double-quoted string literal.
// U+2028 (line separator) and U+2029 (paragraph separator) are treated as
// line terminators in JS source and must be escaped even though JSON.stringify
// does not escape them. U+0000 (null byte) must be escaped to avoid truncation
// in C-style string handling downstream.
// '<' is escaped to '<' so that '</script>' in markdown content cannot
// close an enclosing <script> block when the module is inlined into HTML.
// Note: literal U+2028/U+2029 cannot appear in a regex literal (the parser treats
// them as line terminators), so the pattern is constructed via new RegExp().
const JS_ESCAPE_RE = new RegExp('[\\\\\"<\\n\\r\\0\\u2028\\u2029]', 'g');
const JS_ESCAPE_MAP: Record<string, string> = {
  '\\': '\\\\',
  '"': '\\"',
  '<': '\\u003c',
  '\n': '\\n',
  '\r': '\\r',
  '\0': '\\0',
};
// Computed keys avoid literal U+2028/U+2029 in source — JS parser treats them as line terminators.
JS_ESCAPE_MAP[String.fromCodePoint(0x2028)] = '\\u2028';
JS_ESCAPE_MAP[String.fromCodePoint(0x2029)] = '\\u2029';

function escapeForJs(str: string): string {
  return str.replace(JS_ESCAPE_RE, (ch) => JS_ESCAPE_MAP[ch] ?? ch);
}

// Characters that are safe in JSON but unsafe when embedded inline in a
// <script> block: '<' can close the script tag (e.g. "</script>"); U+2028 and
// U+2029 are JS line terminators that JSON.stringify does not escape.
// Constructed via new RegExp() for the same reason as JS_ESCAPE_RE above.
const SAFE_JSON_RE = new RegExp('[<\\u2028\\u2029]', 'g');
const SAFE_JSON_MAP: Record<string, string> = {
  '<': '\\u003c',
};
SAFE_JSON_MAP[String.fromCodePoint(0x2028)] = '\\u2028';
SAFE_JSON_MAP[String.fromCodePoint(0x2029)] = '\\u2029';

/**
 * JSON-serialize a value for safe inline embedding in a JS script context.
 * JSON.stringify does not escape U+2028 (line separator), U+2029 (paragraph
 * separator), or '<' — all of which can break an inline <script> block or
 * be treated as JS line terminators. Escaping them to their Unicode escape
 * sequences is harmless for JSON consumers but safe for script contexts.
 */
export function safeJsonForJs(value: unknown): string {
  return JSON.stringify(value).replace(SAFE_JSON_RE, (ch) => SAFE_JSON_MAP[ch] ?? ch);
}

type CompileFileOptions = NonNullable<Parameters<MdsApi['compileFile']>[1]>;

const warnedInWatch = new Set<string>();
const QUESTION_CONTROLS = /[\x00-\x1f\x7f-\x9f\u{061c}\u{200e}\u{200f}\u{2028}-\u{202e}\u{2066}-\u{2069}\u{feff}]/gu;

/** The part of a module graph that carries MDS question data through the cache. */
export interface QuestionGraph {
  getModuleIds(): Iterable<string>;
  getModuleInfo(id: string): { meta: { mdsQuestions?: { asked: TransformResult['asked'] } } } | null;
}

export function* graphQuestions(graph: QuestionGraph): Iterable<TransformResult['asked']> {
  for (const id of graph.getModuleIds()) {
    const questions = graph.getModuleInfo(id)?.meta.mdsQuestions;
    if (questions !== undefined) yield questions.asked;
  }
}

/**
 * The options of each {@link MdsApi.compileFile} call, each only
 * when the plugin options set it, and `session` when the transformer has one. A `network`
 * value other than `undefined` goes to `compileFile` as given, because `compileFile`
 * checks it. With no options, the call gets no options.
 */
function compileFileOptions(
  options: MdsPluginOptions | undefined,
  session: unknown,
): CompileFileOptions | undefined {
  if (options == null) return undefined;
  const { vars, ask, today, network } = options;
  if (vars === undefined && ask === undefined && today === undefined && network === undefined) return undefined;
  return {
    ...(vars !== undefined ? { vars } : {}),
    ...(ask !== undefined ? { ask } : {}),
    ...(ask != null ? { askShared: true } : {}),
    ...(today !== undefined ? { today } : {}),
    ...(network !== undefined ? { network } : {}),
    ...(session !== undefined ? { session } : {}),
  };
}

/**
 * A new network session of `mds`. An absent `createNetSession` (an older `@mdscript/mds`)
 * or an absent session value fails: with no session, a compile is not marked as a
 * repeated build.
 */
function newSession(mds: MdsApi): unknown {
  const session = typeof mds.createNetSession === 'function' ? mds.createNetSession() : undefined;
  if (session == null) {
    throw new Error('@mdscript/mds gave no network session: check that the installed version is compatible');
  }
  return session;
}

/**
 * Create a transformer object that bundler plugins (Vite, Rollup, Webpack) use
 * to decide which module IDs to handle and to perform the actual compilation.
 *
 * The transformer is stateful: it lazily initialises the MDS compiler on first
 * use and reuses the same instance across all subsequent transform calls.
 *
 * @param mds - The MDS compiler API (satisfies {@link MdsApi}).  Pass the result
 *   of `import('@mdscript/mds')` or a compatible test double.
 * @param options - The plugin options, or `undefined`.  `options.vars` (the runtime
 *   template variables), answers, the day and the network grant go to every
 *   {@link MdsApi.compileFile} call.
 * @param mode - The {@link BuildMode} of the bundler build, `'repeated'` when absent.
 *   Only `'once'` is a one-time build: each other value counts as `'repeated'`. In a
 *   repeated build with a `network` option (not `undefined` or `null`), the transformer
 *   makes one network session at its first transform and gives it to each compile, so
 *   the compiles are marked as a repeated build and share one record of their effect
 *   requests. With no
 *   {@link MdsApi.createNetSession}, such a transform fails before the compile. The
 *   `network` value is not read or changed.
 * @returns An object with two methods:
 *   - `shouldTransform(id)` — returns `true` when `id` refers to an `.mds` file.
 *   - `transform(id)` — compiles the file and returns the generated JS module source.
 */
export function createMdsTransformer(
  mds: MdsApi,
  options?: MdsPluginOptions,
  mode: BuildMode = 'repeated',
): {
  shouldTransform(id: string): boolean | Promise<boolean>;
  transform(id: string): Promise<TransformResult>;
  unusedAnswerWarning(pages: Iterable<TransformResult['asked']>): string | undefined;
} {
  const initLazy = new LazyInit<void>(async () => { await mds.init(); });
  // Fail closed: only a proven one-time build has no session.
  const repeated = mode !== 'once';
  // The one network session of the transformer: made at the first transform with a
  // network option, and given to each compile after it. A `null` network option is no
  // network option: `compileFile` refuses a session with it.
  let session: unknown;
  const names = Object.keys(options?.ask ?? {}).sort();

  return {
    shouldTransform: checkTransform,

    unusedAnswerWarning(pages) {
      if (names.length === 0) return undefined;
      const unused = new Set(names);
      let sawPage = false;
      for (const asked of pages) {
        if (!Array.isArray(asked)) return undefined;
        sawPage = true;
        for (const name of asked) unused.delete(name);
      }
      if (!sawPage) return undefined;
      const labels: string[] = [];
      for (const name of unused) {
        if (repeated && warnedInWatch.has(name)) continue;
        if (repeated) warnedInWatch.add(name);
        labels.push(JSON.stringify(name.replace(QUESTION_CONTROLS, '?')));
      }
      if (labels.length === 0) return undefined;
      return `No MDS page asks for these answers: ${labels.join(', ')}.`;
    },

    async transform(id: string): Promise<TransformResult> {
      await initLazy.get();
      if (repeated && options?.network != null) session ??= newSession(mds);
      // id is trusted — sourced from the bundler's module resolution pipeline.
      // Callers (vite-plugin, rollup-plugin, webpack-loader) are responsible for
      // stripping query/hash before calling transform().
      const result = await mds.compileFile(id, compileFileOptions(options, session));

      // Branch on the intrinsic kind to emit the correct default export.
      // kind='markdown' → export default "<escaped string>"
      // kind='messages' → export default [ {role, content}, … ] (array literal)
      // Metadata (warnings, dependencies) is emitted identically for both kinds.
      let defaultExport: string;
      switch (result.kind) {
        case 'markdown':
          defaultExport = `export default "${escapeForJs(result.output)}";\n`;
          break;
        case 'messages':
          // Emit the messages array as a JSON literal.
          // safeJsonForJs is used (not escapeForJs) because the value is serialized
          // as JSON, not embedded in a double-quoted JS string.
          defaultExport = `export default ${safeJsonForJs(result.messages)};\n`;
          break;
        default: {
          const _exhaustive: never = result;
          throw new Error(
            `Unhandled compile result kind: ${String((_exhaustive as { kind?: unknown }).kind)}`,
          );
        }
      }

      // Two contracts for one datum (spec.md "Carve-out: functional path
      // references", PF-033):
      // - TransformResult.dependencies is a FUNCTIONAL watch input — bundlers
      //   resolve relative paths against cwd in addWatchFile/addDependency, so
      //   entries must be ABSOLUTE. The WASM backend emits project-root-relative
      //   deps, so they are absolutized here at the boundary (native deps are
      //   already absolute and pass through unchanged).
      // - The emitted `metadata` literal lands in production bundles — an
      //   absolute host path there is an information leak, so it carries
      //   project-root-relative POSIX paths instead.
      // The `remoteInputs` of a result (URL templates and origins) go into neither
      // form: the literal holds the warnings and the local file dependencies only.
      const root = findProjectRoot(dirname(id));
      const absoluteDeps = result.dependencies.map((dep) => toAbsoluteDependency(root, dep));
      const metadataDeps = absoluteDeps.map((dep) => toRootRelativePosix(root, dep));

      const code =
        defaultExport +
        `export const metadata = ${safeJsonForJs({ warnings: result.warnings, dependencies: metadataDeps })};\n`;

      return {
        code,
        dependencies: absoluteDeps,
        warnings: result.warnings,
        ...(result.asked !== undefined ? { asked: result.asked } : {}),
      };
    },
  };
}
