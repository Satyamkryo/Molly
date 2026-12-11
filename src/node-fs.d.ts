/* Minimal "fs" surface for tests that read the design tokens.json
 * source of truth. The app itself never imports node modules. */
declare module "fs" {
  export function existsSync(path: unknown): boolean;
  export function readFileSync(path: unknown, encoding: string): string;
}
