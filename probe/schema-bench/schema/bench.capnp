@0xd58a1c2e3b4f5061;

struct Env { key @0 :Text; value @1 :Text; }
struct ExecStart {
  argv @0 :List(Text);
  cwd @1 :Text;
  env @2 :List(Env);
  hasPty @3 :Bool;
  rows @4 :UInt16;
  cols @5 :UInt16;
}
struct TermChunk { term @0 :Text; seq @1 :UInt64; data @2 :Data; }
struct Progress { work @0 :UInt64; done @1 :UInt64; total @2 :UInt64; message @3 :Text; }
struct FileChunk { path @0 :Text; offset @1 :UInt64; data @2 :Data; last @3 :Bool; }
struct TermInfo {
  id @0 :Text;
  title @1 :Text;
  argv @2 :List(Text);
  cwd @3 :Text;
  hasPid @4 :Bool;
  pid @5 :UInt32;
  state @6 :UInt8;
  createdMs @7 :UInt64;
  lastActivityMs @8 :UInt64;
  tags @9 :List(Env);
  hasScreen @10 :Bool;
}
struct TermList { terms @0 :List(TermInfo); }
