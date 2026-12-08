// A `datalib:photo/…` name, drawn by whichever applet says it serves
// `photo` (its component's `serves`, docs/dev/applets.md): its view of the
// photo, which the document card draws under its title bar, and the
// address of its pictures.

import { parsePhoto } from "@/uri";
import { frontendManifest, gallerySource } from "./frontendRegistry";

/// The applet namespace and component that serve `kind`, or null when no
/// configured applet does.
function servingComponent(kind: string): { ns: string; name: string } | null {
  for (const [ns, entries] of frontendManifest.value) {
    for (const [name, meta] of entries) {
      if ("serves" in meta && meta.serves?.includes(kind)) return { ns, name };
    }
  }
  return null;
}

/// The applet card that draws one photo, by its id: what the document
/// card draws as a photo's body.
export function photoViewSource(photoId: string): string | null {
  const c = servingComponent("photo");
  return c ? gallerySource(c.ns, c.name, [c.ns, photoId]) : null;
}

/// Where one photo's picture is served, `thumb` or `full`.
export function photoImageUrl(photoId: string, size: "thumb" | "full"): string | null {
  const c = servingComponent("photo");
  if (!c) return null;
  return `/applet/${encodeURIComponent(c.ns)}/photo/${encodeURIComponent(photoId)}/image?size=${size}`;
}

/// Where the picture a `datalib:photo/…` name names is served, small; null
/// for any other name, or when no configured applet serves photos.
export function thumbnailUrl(name: string): string | null {
  const id = parsePhoto(name);
  return id ? photoImageUrl(id, "thumb") : null;
}
