const latestReleaseUrl = "https://api.github.com/repos/gnomera40/GNSynth/releases/latest";
const androidApkName = "GNSynth-android-arm64.apk";

export type AndroidUpdate = {
  tag: string;
  version: string;
  assetId: number;
  size: number;
  digest: string;
};

function versionParts(version: string): number[] | undefined {
  if (!/^v?\d+\.\d+(?:\.\d+)?$/.test(version)) return;
  const [major, minor, patch = 0] = version.replace(/^v/, "").split(".").map(Number);
  return [major, minor, patch];
}

export async function checkAndroidUpdate(installedVersion: string): Promise<AndroidUpdate | null> {
  const response = await fetch(latestReleaseUrl, {
    headers: { Accept: "application/vnd.github+json" },
    signal: AbortSignal.timeout(10_000),
  });
  if (response.status === 404) return null;
  if (!response.ok) throw new Error("GitHub release check failed.");

  const release: {
    tag_name?: string;
    assets?: { name?: string; id?: number; size?: number; digest?: string | null }[];
  } = await response.json();
  const installed = versionParts(installedVersion);
  const tag = release.tag_name;
  const latest = typeof tag === "string" ? versionParts(tag) : undefined;
  if (!installed || !latest || !tag) throw new Error("Unrecognized release version.");
  const firstDifference = latest.findIndex((part, index) => part !== installed[index]);
  if (firstDifference < 0 || latest[firstDifference] < installed[firstDifference]) return null;
  const asset = Array.isArray(release.assets) ? release.assets.find(asset => asset?.name === androidApkName) : undefined;
  if (!asset) return null;
  const { id, size, digest } = asset;
  if (typeof id !== "number" || !Number.isSafeInteger(id) || id <= 0 ||
      typeof size !== "number" || !Number.isSafeInteger(size) || size <= 0) {
    throw new Error("GitHub returned invalid APK metadata.");
  }
  return { tag, version: tag.replace(/^v/, ""), assetId: id, size, digest: digest ?? "" };
}
