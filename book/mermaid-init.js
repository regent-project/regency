// Draws the ```mermaid blocks. Mermaid is loaded only by pages that have one.
(() => {
    const blocks = [...document.querySelectorAll("code.language-mermaid")];
    if (blocks.length === 0) return;

    const diagrams = blocks.map((code) => {
        const figure = document.createElement("div");
        figure.className = "mermaid-diagram";
        figure.style.textAlign = "center";
        return { source: code.textContent, block: code.closest("pre"), figure };
    });

    const html = document.documentElement;
    const theme = () =>
        ["coal", "navy", "ayu"].some((name) => html.classList.contains(name)) ? "dark" : "default";
    let drawn;
    let queue = Promise.resolve();

    async function draw() {
        const wanted = theme();
        if (wanted === drawn) return;
        drawn = wanted;
        mermaid.initialize({ startOnLoad: false, theme: wanted });
        for (const [index, { source, block, figure }] of diagrams.entries()) {
            try {
                const { svg } = await mermaid.render(`mermaid-${index}`, source);
                figure.innerHTML = svg;
                block.replaceWith(figure);
            } catch (error) {
                console.error("mermaid:", error);
            }
        }
    }
    const redraw = () => (queue = queue.then(draw));

    const script = document.createElement("script");
    script.src = `${path_to_root}vendor/mermaid-13.0.0.min.js`;
    script.onload = () => {
        redraw();
        new MutationObserver(redraw).observe(html, { attributeFilter: ["class"] });
    };
    document.head.append(script);
})();
