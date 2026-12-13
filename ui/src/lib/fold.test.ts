import { describe, expect, it } from "vitest";
import { fold, foldedIncludes } from "./fold";

describe("fold", () => {
  it("drops Vietnamese accents and case; đ is d", () => {
    expect(fold("Khách hàng")).toBe("khach hang");
    expect(fold("ĐÀ NẴNG đường")).toBe("da nang duong");
    expect(fold("Tiếng Việt ỹ ự")).toBe("tieng viet y u");
    expect(foldedIncludes("Khách hàng VN", "khach")).toBe(true);
  });

  it("keeps spacing symbols that only look like accents", () => {
    expect(fold("a^b`c¨d´e")).toBe("a^b`c¨d´e");
    expect(fold("tbl_^x")).toBe("tbl_^x");
    expect(foldedIncludes("price^2", "^")).toBe(true);
  });
});
