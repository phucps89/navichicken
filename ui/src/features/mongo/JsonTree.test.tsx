import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { i18n } from "@/i18n";
import { renderWithProviders } from "@/test/render";
import { JsonTree } from "./JsonTree";
import { DOC3_TEXT, mockMongo, page, t } from "./testing";

beforeEach(async () => {
  await i18n.changeLanguage("en");
});

function renderTree() {
  const onSelectedChange = vi.fn();
  renderWithProviders(<JsonTree page={page()} resultId="r1" rowOffset={0} selected={[]} onSelectedChange={onSelectedChange} />);
  return { onSelectedChange };
}

const tree = () => screen.getByRole("tree", { name: t("mongo.json.tree") });
const docNode = (n: number) => within(tree()).getByRole("treeitem", { name: t("mongo.json.document", { n }) });
const expand = (node: HTMLElement) => within(node).getAllByRole("button", { name: t("mongo.json.expand") })[0]!;

describe("JsonTree", () => {
  it("JsonTree_expands_lazily_and_shows_types", async () => {
    const calls = mockMongo();
    const user = userEvent.setup();
    renderTree();
    // One node per document, nothing inside them yet.
    expect(within(tree()).getAllByRole("treeitem")).toHaveLength(3);
    expect(docNode(1)).toHaveAttribute("aria-expanded", "false");
    expect(docNode(1)).toHaveTextContent('ObjectId("65a1b2c3d4e5f60718293a01")');

    await user.click(expand(docNode(1)));
    expect(docNode(1)).toHaveAttribute("aria-expanded", "true");
    const field = (name: string) => within(docNode(1)).getByRole("treeitem", { name });
    expect(field("_id")).toHaveTextContent("ObjectId");
    expect(field("name")).toHaveTextContent('"Ana"');
    expect(field("name")).toHaveTextContent("String");
    expect(field("qty")).toHaveTextContent("Int32");
    expect(field("a.b")).toHaveTextContent("Int32");
    expect(field("$k")).toHaveTextContent("String");
    expect(field("meta")).toHaveTextContent("Object");
    // Nested values open on their own: the array's elements are not built yet.
    expect(field("tags")).toHaveTextContent("Array");
    expect(within(field("tags")).queryAllByRole("treeitem")).toHaveLength(0);
    await user.click(expand(field("tags")));
    expect(within(field("tags")).getAllByRole("treeitem")).toHaveLength(2);
    expect(within(field("tags")).getByRole("treeitem", { name: "0" })).toHaveTextContent("String");

    await user.click(expand(docNode(2)));
    expect(within(docNode(2)).getByRole("treeitem", { name: "big" })).toHaveTextContent('NumberLong("9007199254740993")');
    expect(within(docNode(2)).getByRole("treeitem", { name: "big" })).toHaveTextContent("Int64");
    expect(within(docNode(2)).getByRole("treeitem", { name: "name" })).toHaveTextContent("Null");

    // A document too large to come inline is loaded only when opened.
    expect(calls.texts).toEqual([]);
    await user.click(expand(docNode(3)));
    expect(await within(docNode(3)).findByText((_, el) => el?.tagName === "PRE" && el.textContent === DOC3_TEXT)).toBeInTheDocument();
    expect(calls.texts).toEqual([{ resultId: "r1", index: 2 }]);
  });

  it("selects documents by clicking them (⌘/Ctrl adds)", async () => {
    mockMongo();
    const user = userEvent.setup();
    const { onSelectedChange } = renderTree();
    await user.click(within(docNode(2)).getByText('ObjectId("65a1b2c3d4e5f60718293a02")'));
    expect(onSelectedChange).toHaveBeenLastCalledWith([1]);
  });
});
