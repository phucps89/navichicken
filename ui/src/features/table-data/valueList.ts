/**
 * The values of an `IN` / `NOT IN` filter as the user types them: separated
 * by commas, each trimmed, empty ones ignored. A value in double quotes is
 * taken as written (spaces and commas included, `""` for a quote inside),
 * so `"a,b", c` is two values and `""` is one empty value.
 */
export function parseValueList(text: string): string[] {
  const values: string[] = [];
  let current = "";
  let quoted = false;
  let inQuotes = false;
  const push = () => {
    const value = quoted ? current : current.trim();
    if (quoted || value !== "") values.push(value);
    current = "";
    quoted = false;
  };
  for (let i = 0; i < text.length; i++) {
    const c = text[i]!;
    if (inQuotes) {
      if (c !== '"') current += c;
      else if (text[i + 1] === '"') {
        current += '"';
        i++;
      } else inQuotes = false;
    } else if (c === ",") {
      push();
    } else if (c === '"' && !quoted && current.trim() === "") {
      // An opening quote, possibly after spaces (which are dropped).
      inQuotes = true;
      quoted = true;
      current = "";
    } else if (!quoted || c.trim() !== "") {
      // Spaces between a closing quote and the comma are dropped.
      current += c;
    }
  }
  push();
  return values;
}
