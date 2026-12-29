history.scrollRestoration = "manual";
const bootstrapHash = location.hash;
const bootstrapRoute = bootstrapHash.slice(1);
const bootstrapViews = ["overview", "install", "defaults"];
if (document.currentScript.hasAttribute("data-docs")) bootstrapViews.push("docs");
const bootstrapView = bootstrapRoute.startsWith("client-") ? "install" : bootstrapRoute.startsWith("setting-") ? "defaults" : bootstrapViews.includes(bootstrapRoute) ? bootstrapRoute : "overview";
document.documentElement.dataset.initialView = bootstrapView;
if (bootstrapHash) {
    window.__weatherKitInitialHash = bootstrapHash;
    const cleanUrl = new URL(location.href);
    cleanUrl.hash = "";
    history.replaceState(null, "", cleanUrl);
}
