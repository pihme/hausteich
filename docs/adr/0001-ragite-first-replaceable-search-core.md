# RAGite is the first search core but remains replaceable

Hausteich keeps its search and index core behind an internal boundary. RAGite is the first implementation because it provides SQLite storage, CPU embeddings, hybrid search and source linkage, but the intake, query and MCP interfaces do not expose RAGite types or APIs. The owner may replace RAGite if it does not fit or is too slow.
