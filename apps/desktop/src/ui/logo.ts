/** The mark: a lifebuoy ring in the accent gradient on a dark tile. */
export function logo(size: number): SVGSVGElement {
  const ns = "http://www.w3.org/2000/svg";
  const id = `lg${size}`;
  const add = (parent: Element, tag: string, attrs: Record<string, string>) => {
    const el = document.createElementNS(ns, tag);
    for (const [k, v] of Object.entries(attrs)) el.setAttribute(k, v);
    parent.append(el);
    return el;
  };
  const svg = document.createElementNS(ns, "svg");
  for (const [k, v] of Object.entries({ viewBox: "0 0 64 64", width: String(size), height: String(size), "aria-hidden": "true" })) svg.setAttribute(k, v);
  const grad = add(add(svg, "defs", {}), "linearGradient", { id, x1: "0", y1: "0", x2: "1", y2: "1" });
  add(grad, "stop", { offset: "0", "stop-color": "#ff6a5c" });
  add(grad, "stop", { offset: "1", "stop-color": "#ffb27a" });
  add(svg, "rect", { x: "1", y: "1", width: "62", height: "62", rx: "16", fill: "#17171c", stroke: "rgb(255 255 255 / .14)" });
  add(svg, "circle", { cx: "32", cy: "32", r: "15", fill: "none", stroke: `url(#${id})`, "stroke-width": "10" });
  add(svg, "circle", { cx: "32", cy: "32", r: "15", fill: "none", stroke: "#fff", "stroke-width": "10", "stroke-dasharray": "7.85 15.71", "stroke-dashoffset": "3.93", transform: "rotate(45 32 32)" });
  return svg;
}
