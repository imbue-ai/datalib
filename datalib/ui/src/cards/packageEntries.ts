// The changes to the packages a config lists, over whatever reads and
// writes that config: the Sources card's model, which also keeps the text
// its table is drawn from, and the Packages card.
import { installPackage, type PackageLookup, type PackageView } from "@/api";
import {
  addPackage,
  packageIdFor,
  refreshPackages,
  removePackage,
  updatePackage,
} from "@/config/packages";

export type ConfigIo = {
  /// The config as the server has it now, for an edit to build on.
  read(): Promise<string>;
  /// Saves `text`; `what` says what changed. Rejects when it was not saved.
  write(text: string, what: string): Promise<void>;
};

export function packageEntries(io: ConfigIo) {
  return {
    async addPackageEntry(source: string, lookup: PackageLookup) {
      await installPackage(lookup.url, lookup.sha256);
      const text = await io.read();
      const id = packageIdFor(text, lookup.manifest);
      await io.write(
        addPackage(text, { id, source, lookup }),
        `Added the ${lookup.manifest.name} package.`,
      );
      await refreshPackages();
    },
    async updatePackageEntry(id: string, lookup: PackageLookup) {
      await installPackage(lookup.url, lookup.sha256);
      await io.write(
        updatePackage(await io.read(), id, lookup),
        `Updated ${lookup.manifest.name} to ${lookup.manifest.version}.`,
      );
      await refreshPackages();
    },
    async removePackageEntry(id: string) {
      await io.write(removePackage(await io.read(), id), `Removed the ${id} package.`);
    },
    async retryPackage(p: PackageView) {
      await installPackage(p.url, p.sha256);
      await refreshPackages();
    },
  };
}
