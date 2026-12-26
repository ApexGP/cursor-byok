import { readFile, writeFile } from "node:fs/promises";
import { resolve } from "node:path";
import {
  assertRepository,
  isDirectExecution,
  normalizeSemver,
  readOptions,
  required,
} from "./_cli.mjs";

export function normalizeTauriUpdate(manifest, release, repository, version) {
  assertRepository(repository);
  const normalizedVersion = normalizeSemver(version);
  if (manifest?.version !== normalizedVersion) {
    throw new Error(
      `updater manifest version ${manifest?.version ?? "is missing"}; expected ${normalizedVersion}`,
    );
  }
  if (release?.tag_name !== `v${normalizedVersion}`) {
    throw new Error(
      `GitHub release tag ${release?.tag_name ?? "is missing"}; expected v${normalizedVersion}`,
    );
  }
  if (
    !manifest.platforms ||
    typeof manifest.platforms !== "object" ||
    Array.isArray(manifest.platforms) ||
    Object.keys(manifest.platforms).length === 0
  ) {
    throw new Error("updater manifest has no platforms");
  }

  const assetsBySourceUrl = new Map();
  const publicAssetUrls = new Set();
  for (const asset of release.assets ?? []) {
    if (!asset?.id || !asset?.name) continue;
    const publicUrl = `https://github.com/${repository}/releases/download/v${normalizedVersion}/${encodeURIComponent(asset.name)}`;
    assetsBySourceUrl.set(
      `https://api.github.com/repos/${repository}/releases/assets/${asset.id}`,
      publicUrl,
    );
    if (asset.browser_download_url) {
      assetsBySourceUrl.set(asset.browser_download_url, publicUrl);
    }
    publicAssetUrls.add(publicUrl);
  }

  for (const [platform, entry] of Object.entries(manifest.platforms)) {
    if (!entry?.signature || !entry?.url) {
      throw new Error(`updater platform ${platform} is missing its URL or signature`);
    }
    const publicUrl = assetsBySourceUrl.get(entry.url) ?? entry.url;
    if (!publicAssetUrls.has(publicUrl)) {
      throw new Error(`updater platform ${platform} references an unknown release asset`);
    }
    entry.url = publicUrl;
  }

  return manifest;
}

async function main() {
  const options = readOptions(process.argv.slice(2));
  const manifestPath = resolve(required(options, "manifest"));
  const releasePath = resolve(required(options, "release"));
  const repository = assertRepository(required(options, "repository"));
  const version = normalizeSemver(required(options, "version"));

  const manifest = JSON.parse(await readFile(manifestPath, "utf8"));
  const release = JSON.parse(await readFile(releasePath, "utf8"));
  const normalized = normalizeTauriUpdate(
    manifest,
    release,
    repository,
    version,
  );
  await writeFile(manifestPath, `${JSON.stringify(normalized, null, 2)}\n`);
}

if (isDirectExecution(import.meta.url, process.argv[1])) {
  main().catch((error) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  });
}
