import { readFile, writeFile } from "node:fs/promises";
import { basename, resolve } from "node:path";
import {
  assertRepository,
  isDirectExecution,
  normalizeSemver,
  readOptions,
  required,
} from "./_cli.mjs";

export function generatePortableUpdate({ version, repository, assetName, signature }) {
  const normalizedVersion = normalizeSemver(version);
  assertRepository(repository);
  if (!assetName || basename(assetName) !== assetName) {
    throw new Error("asset name must be a file name");
  }
  if (!signature.trim()) throw new Error("signature is required");

  return {
    version: normalizedVersion,
    notes: `Cursor BYOK v${normalizedVersion}`,
    pub_date: new Date().toISOString(),
    platforms: {
      "windows-x86_64": {
        signature: signature.trim(),
        url: `https://github.com/${repository}/releases/download/v${normalizedVersion}/${encodeURIComponent(assetName)}`,
      },
    },
  };
}

async function main() {
  const options = readOptions(process.argv.slice(2));
  const version = required(options, "version");
  const repository = required(options, "repository");
  const asset = required(options, "asset");
  const signaturePath = resolve(required(options, "signature"));
  const output = resolve(required(options, "output"));
  const manifest = generatePortableUpdate({
    version,
    repository,
    assetName: basename(asset),
    signature: await readFile(signaturePath, "utf8"),
  });
  await writeFile(output, `${JSON.stringify(manifest, null, 2)}\n`);
}

if (isDirectExecution(import.meta.url, process.argv[1])) {
  main().catch((error) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  });
}
