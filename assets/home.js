const views = [...document.querySelectorAll("[data-view]")];
const navigation = [...document.querySelectorAll(".page-navigation [data-view-link]")];
const initialHash = window.__weatherKitInitialHash ?? location.hash;
const groups = [...document.querySelectorAll("[data-tab-group]")].map(list => ({
    list,
    name: list.dataset.tabGroup,
    tabs: [...list.querySelectorAll("[data-tab]")],
    panels: [...document.querySelectorAll(`[data-panel-group="${list.dataset.tabGroup}"]`)],
}));
const narrowLayout = matchMedia("(max-width: 767px)");
let entryFrame;

if (initialHash && location.hash) {
    const cleanUrl = new URL(location.href);
    cleanUrl.hash = "";
    history.replaceState(null, "", cleanUrl);
}

function select(group, value, focus = false) {
    const target = group.tabs.find(tab => tab.dataset.tab === value) ?? group.tabs[0];
    for (const tab of group.tabs) {
        const active = tab === target;
        tab.setAttribute("aria-selected", String(active));
        tab.tabIndex = active ? 0 : -1;
    }
    for (const panel of group.panels) {
        const active = panel.dataset.panel === target.dataset.tab;
        panel.hidden = !active;
        panel.inert = !active;
    }
    if (focus) target.focus();
}

function route(focusHeading = false, initialRouteHash = undefined) {
    const url = new URL(location.href);
    let viewId = (initialRouteHash ?? url.hash).slice(1) || "overview";
    if (viewId.startsWith("client-")) {
        url.searchParams.set("client", viewId.slice(7));
        viewId = "install";
    } else if (viewId.startsWith("setting-")) {
        url.searchParams.set("setting", viewId.slice(8));
        viewId = "defaults";
    }
    if (!views.some(view => view.id === viewId)) viewId = "overview";
    const target = views.find(view => view.id === viewId);
    const changed = target.hidden;
    for (const view of views) view.hidden = view !== target;
    for (const link of navigation) {
        if (link.dataset.viewLink === viewId) link.setAttribute("aria-current", "page");
        else link.removeAttribute("aria-current");
    }
    for (const group of groups) select(group, url.searchParams.get(group.name));
    if (changed && initialRouteHash === undefined) {
        cancelAnimationFrame(entryFrame);
        for (const view of views) view.removeAttribute("data-entering");
        target.dataset.entering = "true";
        entryFrame = requestAnimationFrame(() => {
            target.removeAttribute("data-entering");
            entryFrame = undefined;
        });
    }
    if (viewId === "overview") {
        url.searchParams.delete("client");
        url.searchParams.delete("setting");
    } else if (viewId === "install") {
        url.searchParams.delete("setting");
    } else if (viewId === "defaults") {
        url.searchParams.delete("client");
    } else if (viewId === "docs") {
        url.searchParams.delete("client");
        url.searchParams.delete("setting");
    }
    if (initialRouteHash === undefined) {
        // Adding a fragment to a bare URL during load can scroll to the section.
        if (url.hash) url.hash = viewId;
        if (url.href !== location.href) history.replaceState(null, "", url);
    } else {
        url.hash = "";
        if (url.href !== location.href) history.replaceState(null, "", url);
        const restoreInitialRoute = () => {
            const restoredUrl = new URL(location.href);
            restoredUrl.hash = viewId;
            history.replaceState(null, "", restoredUrl);
            window.scrollTo({ top: 0, behavior: "instant" });
        };
        if (document.readyState === "complete") setTimeout(restoreInitialRoute, 0);
        else window.addEventListener("load", () => setTimeout(restoreInitialRoute, 0), { once: true });
    }
    if (changed) window.scrollTo({ top: 0, behavior: "instant" });
    if (focusHeading) target.querySelector("h1, h2")?.focus({ preventScroll: true });
    document.title = `WeatherKit — ${{ overview: "天气数据接入", install: "客户端安装", defaults: "默认设置", docs: "使用文档" }[viewId]}`;
    document.documentElement.removeAttribute("data-initial-view");
}

function choose(group, tab, moveFocus = false) {
    const url = new URL(location.href);
    url.searchParams.set(group.name, tab.dataset.tab);
    if (group.name === "client") url.searchParams.delete("setting");
    if (group.name === "setting") url.searchParams.delete("client");
    url.hash = group.name === "client" ? "install" : "defaults";
    history.replaceState(null, "", url);
    select(group, tab.dataset.tab, moveFocus);
}

function updateOrientation() {
    const settings = groups.find(group => group.name === "setting");
    settings?.list.setAttribute("aria-orientation", narrowLayout.matches ? "horizontal" : "vertical");
}

for (const group of groups) {
    for (const tab of group.tabs)
        tab.addEventListener("click", event => {
            if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
            event.preventDefault();
            choose(group, tab);
        });
    group.list.addEventListener("keydown", event => {
        const current = group.tabs.indexOf(document.activeElement);
        if (current === -1) return;
        const vertical = group.list.getAttribute("aria-orientation") === "vertical";
        const nextKey = vertical ? "ArrowDown" : "ArrowRight";
        const previousKey = vertical ? "ArrowUp" : "ArrowLeft";
        let next;
        if (event.key === nextKey) next = (current + 1) % group.tabs.length;
        else if (event.key === previousKey) next = (current - 1 + group.tabs.length) % group.tabs.length;
        else if (event.key === "Home") next = 0;
        else if (event.key === "End") next = group.tabs.length - 1;
        else return;
        event.preventDefault();
        choose(group, group.tabs[next], true);
    });
}

for (const link of document.querySelectorAll("[data-view-link], .brand")) {
    link.addEventListener("click", event => {
        if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
        event.preventDefault();
        const url = new URL(location.href);
        url.hash = link.getAttribute("href");
        if (url.href !== location.href) history.pushState(null, "", url);
        route(true);
        window.scrollTo({ top: 0, behavior: "instant" });
    });
}

for (const button of document.querySelectorAll("[data-copy]")) {
    let reset;
    button.addEventListener("click", async () => {
        const original = button.dataset.label ?? button.textContent;
        button.dataset.label = original;
        const status = button.closest(".address-book").querySelector('[role="status"]');
        clearTimeout(reset);
        button.disabled = true;
        button.textContent = "复制中…";
        status.textContent = "";
        try {
            await navigator.clipboard.writeText(button.dataset.copy);
            button.textContent = "已复制";
            status.dataset.error = "false";
            status.textContent = `${original === "复制地址" ? "模块地址" : "安装链接"}已复制。`;
        } catch {
            button.textContent = "手动复制";
            status.dataset.error = "true";
            status.textContent = "剪贴板不可用，请选中上方链接复制。";
            const input = button.closest(".address-label").nextElementSibling;
            input?.focus();
            input?.select();
        } finally {
            button.disabled = false;
            reset = setTimeout(() => {
                button.textContent = original;
            }, 2500);
        }
    });
}

document.querySelector(".skip-navigation")?.addEventListener("click", event => {
    event.preventDefault();
    document.getElementById("main").focus();
});

window.addEventListener("popstate", () => route(true));
window.addEventListener("hashchange", () => route(true));
narrowLayout.addEventListener("change", updateOrientation);
updateOrientation();
document.querySelector(".settings-content")?.setAttribute("data-stable", "true");
route(false, initialHash || undefined);
