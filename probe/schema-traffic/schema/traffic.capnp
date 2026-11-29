@0xd58a1c2e3b4f5062;
struct TermOutput { term @0 :Text; seq @1 :UInt64; data @2 :Data; }
struct Progress { work @0 :UInt64; done @1 :UInt64; total @2 :UInt64; message @3 :Text; }
struct FileChunk { transfer @0 :UInt64; offset @1 :UInt64; data @2 :Data; }
struct DirEntry { name @0 :Text; kind @1 :UInt8; size @2 :UInt64; mtimeMs @3 :UInt64; mode @4 :UInt32; }
struct DirListing { path @0 :Text; entries @1 :List(DirEntry); }
