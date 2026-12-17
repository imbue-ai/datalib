// Counts visits to this page with Imbue's Google Tag Manager container, the
// way imbue.com does: Google's consent mode starts every kind of storage
// denied, and only "Accept all" in the banner grants it. The choice is kept
// in localStorage under the key imbue.com uses, as the same JSON.

window.dataLayer = window.dataLayer || [];
function gtag() {
  dataLayer.push(arguments);
}

const CONSENT_KEY = "consent";
const GTM_CONTAINER = "GTM-W6KPP2NL";

function storedConsent() {
  try {
    const kept = localStorage.getItem(CONSENT_KEY);
    return kept === null ? null : JSON.parse(kept);
  } catch {
    return null;
  }
}

function consentOf(granted) {
  const value = granted ? "granted" : "denied";
  return {
    ad_storage: value,
    ad_user_data: value,
    ad_personalization: value,
    analytics_storage: value,
  };
}

gtag("consent", "default", storedConsent() ?? consentOf(false));
dataLayer.push({ "gtm.start": Date.now(), event: "gtm.js" });
const loader = document.createElement("script");
loader.async = true;
loader.src = `https://www.googletagmanager.com/gtm.js?id=${GTM_CONTAINER}`;
document.head.appendChild(loader);

function choose(granted) {
  const consent = consentOf(granted);
  gtag("consent", "update", consent);
  try {
    localStorage.setItem(CONSENT_KEY, JSON.stringify(consent));
  } catch {
    // Storage can be unavailable (privacy modes): the choice lasts this visit.
  }
  document.getElementById("consent").hidden = true;
}

document.addEventListener("DOMContentLoaded", () => {
  const banner = document.getElementById("consent");
  banner.hidden = storedConsent() !== null;
  document.getElementById("consent-reject").addEventListener("click", () => choose(false));
  document.getElementById("consent-accept").addEventListener("click", () => choose(true));
  document.getElementById("consent-manage").addEventListener("click", () => {
    banner.hidden = false;
  });
});
