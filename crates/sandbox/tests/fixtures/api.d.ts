declare namespace calendar {
  // List events.
  function events(input: null): Promise<"busy" | "free" | null | 2 | true>;
}
declare namespace mail {
  namespace folders {
    // Folders */ are safe.
    function list(input: { [key: string]: unknown; }): Promise<string | number>;
  }
  // Search mail.
  // Returns matching items.
  function search(input: { "folders"?: Array<string>; "limit"?: number; "query": string; }): Promise<Array<{ "id": string; "seen": boolean; }>>;
}
