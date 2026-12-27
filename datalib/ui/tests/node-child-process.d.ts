// Just what the specs use, rather than pulling in @types/node.
declare module "node:child_process" {
  export function execFile(
    file: string,
    args: string[],
    options: { env: Record<string, string> },
    done: (error: { code?: number | string } | null, stdout: string, stderr: string) => void,
  ): void;
}
