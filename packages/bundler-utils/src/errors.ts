import type { FormattedError } from './types.js';

interface MdsErrorLike {
  message: string;
  code?: string;
  help?: string;
  span?: { line?: number; column?: number };
  file?: string;
}

function isMdsErrorLike(err: unknown): err is MdsErrorLike {
  if (!(err instanceof Error)) return false;
  if (!('code' in err) || typeof err.code !== 'string') return false;
  return err.code.startsWith('mds::');
}

/**
 * Tells if `file`, a path below the project root, can name the module `id`, an absolute path.
 * The root is not known here, so a file nearer to the root with the same end also matches.
 */
function isModule(file: string, id: string): boolean {
  const path = id.replaceAll('\\', '/');
  return path === file || path.endsWith(`/${file}`);
}

/**
 * Formats a compiler error (or any thrown value) into a `FormattedError` suitable for bundler
 * error reporting. The message names the file of the fault. A fault in an imported file gets no
 * `line` and no `column`: a bundler shows these as a place in the module `id`.
 */
export function formatMdsError(err: unknown, id: string): FormattedError {
  if (isMdsErrorLike(err)) {
    let message = err.message;
    if (err.help !== undefined) message += `\n  help: ${err.help}`;
    const result: FormattedError = { message, id };
    const { line, column } = err.span ?? {};
    if (err.file !== undefined) {
      const place = [err.file, line, column].filter((part) => part !== undefined).join(':');
      result.message += `\n  at ${place}`;
      if (!isModule(err.file, id)) return result;
    }
    if (line !== undefined) result.line = line;
    if (column !== undefined) result.column = column;
    return result;
  }
  if (err instanceof Error) {
    return { message: err.message, id };
  }
  return { message: String(err), id };
}
