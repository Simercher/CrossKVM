import { test } from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, mkdtempSync, readFileSync, writeFileSync, rmSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { tmpdir } from 'node:os'
import { execFileSync, spawnSync } from 'node:child_process'
import { patchEngine } from './patch-engine.mjs'

const hasQmake = spawnSync('qmake', ['-v'], { stdio: 'ignore' }).status === 0

// Test the actual patched sendOptions body against a small native fixture;
// no network, display, physical input or installed application is used.
function patchedFixture(run) {
  const root = resolve(import.meta.dirname, '..')
  const dir = mkdtempSync(join(tmpdir(), 'ddc-core-test-'))
  try {
    const bundled = join(root, 'src-tauri/resources/deskflow/deskflow-1.27.0-source.tar.gz')
    const archive = existsSync(bundled)
      ? bundled
      : join(root, '.engine-cache/deskflow-1.27.0-source.tar.gz')
    execFileSync('tar', ['-xzf', process.env.DESKFLOW_DDC_SOURCE_ARCHIVE || archive, '-C', dir])
    const source = join(dir, 'deskflow-081f6478e654a112168879e67a41ce7d7e4ae3af')
    patchEngine(source, root)
    run({ root, dir, source })
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
}

function cppMethod(text, signature) {
  const start = text.indexOf(signature)
  assert.ok(start >= 0, `Missing method: ${signature}`)
  const opening = text.indexOf('{', start)
  let depth = 1
  for (let at = opening + 1; at < text.length; ++at) {
    if (text[at] === '{') ++depth
    if (text[at] === '}' && --depth === 0) return text.slice(start, at + 1)
  }
  throw new Error(`Unterminated method: ${signature}`)
}

test('layout reloads preserve option timers; changed options and new clients still receive them', () => {
  patchedFixture(({ root, dir, source }) => {
    const server = readFileSync(join(source, 'src/lib/server/Server.cpp'), 'utf8')
    const body = server.slice(
      server.indexOf('void Server::sendOptions('),
      server.indexOf('void Server::processOptions()'),
    )
    const harness = `
#include <cassert>
#include <cstdint>
#include <map>
#include <string>
#include <vector>
using OptionsList = std::vector<uint32_t>;
struct Config { using ScreenOptions = std::map<uint32_t, uint32_t>;
  ScreenOptions local, global;
  const ScreenOptions *getOptions(const std::string &name) const { return name.empty() ? &global : &local; }
};
struct BaseClientProxy { int resets=0, sets=0; OptionsList received;
  void resetOptions() { ++resets; }
  void setOptions(const OptionsList &v) { ++sets; received=v; }
};
struct Server { Config *m_config; mutable std::map<BaseClientProxy *, OptionsList> m_ddcSentOptions;
  std::string getName(BaseClientProxy *) const { return "peer"; }
  void sendOptions(BaseClientProxy *) const;
};
${body}
int main() {
  Config config; config.local[1]=10; config.global[2]=3000;
  Server server{&config,{}}; BaseClientProxy first, second;
  server.sendOptions(&first);
  for (int i=0; i<10000; ++i) server.sendOptions(&first);
  assert(first.resets==1 && first.sets==1);
  config.global[2]=4000; server.sendOptions(&first);
  assert(first.resets==2 && first.sets==2 && first.received.back()==4000);
  config.local.clear(); config.global.clear(); server.sendOptions(&first);
  assert(first.resets==3 && first.received.empty());
  server.sendOptions(&second); assert(second.resets==1);
  server.m_ddcSentOptions.erase(&first); server.sendOptions(&first);
  assert(first.resets==4); // reconnect even if the allocator reuses a pointer
}
`
    writeFileSync(join(dir, 'options.cpp'), harness)
    execFileSync('clang++', [
      '-std=c++20',
      '-Wall',
      '-Wextra',
      '-Werror',
      join(dir, 'options.cpp'),
      '-o',
      join(dir, 'options'),
    ])
    execFileSync(join(dir, 'options'))
    assert.match(server, /m_ddcSentOptions\.erase\(client\);\s+m_clients\.erase/)
    const mac = readFileSync(join(source, 'src/lib/platform/OSXComputer.mm'), 'utf8')
    for (const method of ['enter', 'leave']) {
      const body = mac.slice(mac.indexOf(`void OSXComputer::${method}()`))
      assert.match(body, /if \(m_isPrimary && m_eventTapRunLoop/)
    }
    const disable = mac.slice(
      mac.indexOf('void OSXComputer::disable()'),
      mac.indexOf('void OSXComputer::enter()'),
    )
    assert.ok(disable.indexOf('m_eventTapThread.join()') < disable.indexOf('showCursor()'))
    assert.throws(() => patchEngine(source, root), /patch context changed/)
  })
})

test('receiver geometry stays consistent across entry, movement, route changes and stale packets', () => {
  patchedFixture(({ dir, source }) => {
    const mac = readFileSync(join(source, 'src/lib/platform/OSXComputer.mm'), 'utf8')
    const shape =
      cppMethod(mac, 'void OSXComputer::getShape(') +
      cppMethod(mac, 'void OSXComputer::refreshDdcReceiverShape(')
    const cursor = cppMethod(mac, 'void OSXComputer::getCursorPos(')
    const move = cppMethod(mac, 'void OSXComputer::fakeMouseMove(')
    const harness = `
#include <algorithm>
#include <array>
#include <cassert>
#include <cstdint>
#define LOG_INFO(...) ((void)0)
struct CGPoint { double x, y; };
using CGEventRef = void *;
static CGPoint actual{3271,660};
CGEventRef CGEventCreate(void *) { return nullptr; }
CGPoint CGEventGetLocation(CGEventRef) { return actual; }
void CFRelease(CGEventRef) {}
enum class EventTypes { ComputerShapeChanged };
static std::array<int32_t,4> route{0,0,1352,878};
std::array<int32_t,4> ddcReceiverShape(int,int,int,int) { return route; }
struct OSXComputer {
 bool m_isPrimary=false, m_isOnComputer=true;
 mutable bool m_cursorPosValid=false;
 int m_x=0,m_y=0,m_w=3272,m_h=1160,notices=0;
 mutable int m_xCursor=0,m_yCursor=0;
 std::array<int32_t,4> m_ddcReceiverShape{};
 void getShape(int32_t&,int32_t&,int32_t&,int32_t&) const;
 void refreshDdcReceiverShape(bool);
 void getCursorPos(int32_t&,int32_t&) const;
 void fakeMouseMove(int32_t,int32_t);
 void postMouseEvent(CGPoint &p) { actual=p; }
 void sendEvent(EventTypes) { ++notices; }
};
${shape}
${cursor}
${move}
int main() {
 OSXComputer receiver; receiver.refreshDdcReceiverShape(false);
 int x,y,w,h; receiver.getShape(x,y,w,h);
 assert(x==0 && y==0 && w==1352 && h==878);
 // Provider maps into the advertised shape, then continues in that space.
 receiver.fakeMouseMove(x+w-1,660); assert(actual.x==1351);
 for (int i=1;i<300;++i) { receiver.fakeMouseMove(x+w-1-i,660); assert(actual.x==1351-i); }
 receiver.fakeMouseMove(3271,1100); assert(actual.x==1351 && actual.y==877);
 // Switching the shared picture back expands the same native protocol shape.
 route={0,0,3272,1160}; receiver.refreshDdcReceiverShape(true);
 receiver.getShape(x,y,w,h); assert(w==3272 && receiver.notices==1);
 receiver.fakeMouseMove(3000,800); assert(actual.x==3000);
 // Restricting a live stream clamps old packets while info/ACK is in flight.
 route={-1352,-100,1352,878}; receiver.refreshDdcReceiverShape(true);
 assert(actual.x==-1 && receiver.notices==2);
 receiver.fakeMouseMove(3271,1100); assert(actual.x==-1 && actual.y==777);
 receiver.refreshDdcReceiverShape(true); assert(receiver.notices==2);
 // Provider geometry and ordinary physical cursor behavior remain unchanged.
 OSXComputer primary; primary.m_isPrimary=true;
 primary.refreshDdcReceiverShape(true); primary.getShape(x,y,w,h);
 assert(w==3272 && primary.notices==0);
}
`
    writeFileSync(join(dir, 'receiver.cpp'), harness)
    execFileSync('clang++', [
      '-std=c++20',
      '-Wall',
      '-Wextra',
      '-Werror',
      join(dir, 'receiver.cpp'),
      '-o',
      join(dir, 'receiver'),
    ])
    execFileSync(join(dir, 'receiver'))
  })
})

test('local hardware restores the receiver cursor without letting injected moves reveal it', () => {
  patchedFixture(({ dir, source }) => {
    const mac = readFileSync(join(source, 'src/lib/platform/OSXComputer.mm'), 'utf8')
    const callback = cppMethod(mac, 'CGEventRef\nOSXComputer::handleCGInputEventSecondary(')
    const show = cppMethod(mac, 'void OSXComputer::showCursor()')
    const hide = cppMethod(mac, 'void OSXComputer::hideCursor()')
    const harness = `
#include <cassert>
#include <cstdint>
#include <mutex>
#define LOG_DEBUG(...) ((void)0)
#define LOG_ERR(...) ((void)0)
#define LOG_INFO(...) ((void)0)
using CGEventType=int; using CGEventRef=int64_t*; using CGEventTapProxy=void*;
using CFStringRef=void*; using CGError=int;
enum { kCGEventMouseMoved=1,kCGEventLeftMouseDragged=2,kCGEventRightMouseDragged=3,
 kCGEventOtherMouseDragged=4,kCGEventLeftMouseDown=5,kCGEventRightMouseDown=6,
 kCGEventOtherMouseDown=7,kCGEventScrollWheel=8,kCGEventTapDisabledByTimeout=9,
 kCGEventSourceUnixProcessID=10,kCFStringEncodingMacRoman=0,kCGErrorSuccess=0 };
void *kCFBooleanTrue=nullptr;
CFStringRef CFStringCreateWithCString(void*,const char*,int){return nullptr;}
int _CGSDefaultConnection(){return 0;}
void CGSSetConnectionProperty(int,int,CFStringRef,void*){}
void CFRelease(CFStringRef){}
int shown=0,hidden=0;
CGError CGDisplayShowCursor(int){++shown;return 0;}
CGError CGDisplayHideCursor(int){++hidden;return 0;}
void CGAssociateMouseAndMouseCursorPosition(bool){}
void CGEventTapEnable(void*,bool){}
int64_t CGEventGetIntegerValueField(CGEventRef e,int){return *e;}
struct OSXComputer {
 bool m_isPrimary=false,m_cursorHidden=false; int m_displayID=1; void *m_eventTapPort=nullptr;
 std::mutex m_ddcCursorMutex;
 void showCursor(); void hideCursor(); void logCursorVisibility(){}
 static CGEventRef handleCGInputEventSecondary(CGEventTapProxy,CGEventType,CGEventRef,void*);
};
${show}
${hide}
${callback}
int main() {
 OSXComputer receiver; int64_t hardware=0,engine=456,helper=789;
 receiver.hideCursor(); receiver.hideCursor(); assert(hidden==1);
 receiver.handleCGInputEventSecondary(nullptr,kCGEventMouseMoved,&engine,&receiver);
 receiver.handleCGInputEventSecondary(nullptr,kCGEventMouseMoved,&helper,&receiver);
 assert(shown==0 && receiver.m_cursorHidden);
 receiver.handleCGInputEventSecondary(nullptr,kCGEventMouseMoved,&hardware,&receiver);
 assert(shown==1 && !receiver.m_cursorHidden);
 for(int i=0;i<10000;++i) receiver.handleCGInputEventSecondary(nullptr,kCGEventMouseMoved,&hardware,&receiver);
 assert(shown==1);
 receiver.hideCursor(); assert(hidden==2);
 receiver.handleCGInputEventSecondary(nullptr,kCGEventLeftMouseDown,&hardware,&receiver);
 assert(shown==2);
 receiver.hideCursor(); receiver.showCursor(); receiver.showCursor();
 assert(hidden==3 && shown==3); // remote enter / local recovery / shutdown stay balanced
}
`
    writeFileSync(join(dir, 'cursor.cpp'), harness)
    execFileSync('clang++', [
      '-std=c++20',
      '-Wall',
      '-Wextra',
      '-Werror',
      join(dir, 'cursor.cpp'),
      '-o',
      join(dir, 'cursor'),
    ])
    execFileSync(join(dir, 'cursor'))
  })
})

test(
  'receiver route rejects stale displays, invalid geometry and disabled configuration',
  { skip: process.platform !== 'darwin' || !hasQmake },
  () => {
    patchedFixture(({ root, dir }) => {
      const qt = execFileSync('qmake', ['-query', 'QT_INSTALL_PREFIX'], { encoding: 'utf8' }).trim()
      const harness = `
#include <QCoreApplication>
#include <QTemporaryDir>
#include <cassert>
#include "receiver-route.h"
static CGRect screen = CGRectMake(0,0,1352,878);
extern "C" boolean_t CGDisplayIsActive(CGDirectDisplayID display) { return display == 1; }
extern "C" CGRect CGDisplayBounds(CGDirectDisplayID) { return screen; }
int main(int argc, char **argv) {
 QCoreApplication app(argc,argv); QTemporaryDir dir;
 const auto path = dir.filePath("route.json");
 qputenv("DESKFLOW_DDC_RECEIVER_ROUTE", path.toUtf8());
 const std::array<int32_t,4> full{0,0,3272,1160}, visible{0,0,1352,878};
 auto shape=[&] { return ddcReceiverShape(0,0,3272,1160); };
 auto write=[&](const QByteArray &bytes) { QFile file(path); assert(file.open(QIODevice::WriteOnly)); file.write(bytes); };
 assert(shape()==full);
 auto config=QJsonObject{{"schema",1},{"enabled",true},{"displayId","1"},
   {"bounds",QJsonObject{{"x",0},{"y",0},{"width",1352},{"height",878}}}};
 auto save=[&] { write(QJsonDocument(config).toJson()); };
 save(); assert(shape()==visible);
 config["enabled"]=false; save(); assert(shape()==full);
 config["enabled"]=true; config["displayId"]="2"; save(); assert(shape()==full);
 config["displayId"]="invalid"; save(); assert(shape()==full);
 config["displayId"]="1"; config["schema"]=2; save(); assert(shape()==full);
 config["schema"]=1; save(); screen.origin.x=100; assert(shape()==full);
 screen.origin.x=0; screen.size.width=4000; assert(shape()==full);
 screen.size.width=1352; assert(shape()==visible);
 write("{bad json"); assert(shape()==full);
 write(QByteArray(4096,'x')); assert(shape()==full);
 screen=CGRectMake(-1352,-100,1352,878);
 config["bounds"]=QJsonObject{{"x",-1352},{"y",-100},{"width",1352},{"height",878}};
 save();
 const std::array<int32_t,4> negative{-1352,-100,1352,878};
 assert(ddcReceiverShape(-1352,-100,3272,1160)==negative);
 qunsetenv("DESKFLOW_DDC_RECEIVER_ROUTE"); assert(shape()==full);
}
`
      writeFileSync(join(dir, 'route.cpp'), harness)
      execFileSync('clang++', [
        '-std=c++20',
        '-Wall',
        '-Wextra',
        '-Werror',
        `-I${join(root, 'resources/vendor/deskflow')}`,
        `-I${join(qt, 'lib/QtCore.framework/Headers')}`,
        `-F${join(qt, 'lib')}`,
        '-framework',
        'QtCore',
        `-Wl,-rpath,${join(qt, 'lib')}`,
        join(dir, 'route.cpp'),
        '-o',
        join(dir, 'route'),
      ])
      execFileSync(join(dir, 'route'))
    })
  },
)

test('windows primary drops post-leave phantom warp deltas while preserving normal motion', () => {
  patchedFixture(({ dir, source }) => {
    const win = readFileSync(join(source, 'src/lib/platform/MSWindowsComputer.cpp'), 'utf8')
    const winHeader = readFileSync(join(source, 'src/lib/platform/MSWindowsComputer.h'), 'utf8')
    assert.match(winHeader, /uint64_t m_ddcLeaveUntil = 0;/)
    const onMouseMove = cppMethod(win, 'bool MSWindowsComputer::onMouseMove(')
    const harness = `
#include <cassert>
#include <cstdint>
#include <utility>
#include <vector>
#define LOG_VERBOSE(...) ((void)0)
#define LOG_DEBUG(...) ((void)0)
#define LOG_INFO(...) (++dropped)
static int dropped = 0;
static uint64_t nowMs = 1000;
static uint64_t GetTickCount64() { return nowMs; }
enum class EventTypes { PrimaryComputerMotionOnPrimary, PrimaryComputerMotionOnSecondary };
struct MotionInfo {
  int32_t x, y;
  static MotionInfo *alloc(int32_t x, int32_t y) { return new MotionInfo{x, y}; }
};
struct MSWindowsComputer {
  bool m_isOnComputer = false;
  int32_t m_x = 0, m_y = 0, m_w = 7680, m_h = 2160;
  int32_t m_xCenter = 1920, m_yCenter = 1080;
  int32_t m_xCursor = 1920, m_yCursor = 1080;
  uint64_t m_ddcLeaveUntil = 0;
  std::vector<std::pair<int32_t, int32_t>> sent;
  bool ignore() const { return false; }
  void saveMousePosition(int32_t x, int32_t y) { m_xCursor = x; m_yCursor = y; }
  void warpCursorNoFlush(int32_t, int32_t) {}
  void sendEvent(EventTypes, void *data) {
    auto *info = static_cast<MotionInfo *>(data);
    sent.emplace_back(info->x, info->y);
    delete info;
  }
  bool onMouseMove(int32_t mx, int32_t my);
};
${onMouseMove}
int main() {
  MSWindowsComputer win;
  // Simulate leaving a dual-4K Windows primary (m_w=7680, m_xCenter=1920, m_yCenter=1080).
  win.m_isOnComputer = false;
  win.m_ddcLeaveUntil = nowMs + 150;
  win.saveMousePosition(1920, 1080);

  // Stale pre-warp event from edge (3840, 2000) -> delta (+1920, +920) bypasses bogusZone
  // on dual-4K (5760 > 1920) but must be dropped by the post-leave guard.
  win.onMouseMove(3840, 2000);
  assert(win.sent.empty() && dropped == 1);

  // Rebound event to center (1922, 1081) before PRE_WARP -> delta (-1918, -919) also dropped.
  win.onMouseMove(1922, 1081);
  assert(win.sent.empty() && dropped == 2);

  // Normal small motion during the 150ms window passes immediately.
  win.saveMousePosition(1920, 1080);
  win.onMouseMove(1928, 1085);
  assert(win.sent.size() == 1 && win.sent[0].first == 8 && win.sent[0].second == 5);

  // After the 150ms window expires, guard disarms.
  nowMs += 200;
  win.saveMousePosition(1920, 1080);
  win.onMouseMove(2400, 1080);
  assert(win.m_ddcLeaveUntil == 0 && win.sent.size() == 2 && win.sent[1].first == 480);
}
`
    writeFileSync(join(dir, 'win-primary.cpp'), harness)
    execFileSync('clang++', [
      '-std=c++20',
      '-Wall',
      '-Wextra',
      '-Werror',
      join(dir, 'win-primary.cpp'),
      '-o',
      join(dir, 'win-primary'),
    ])
    execFileSync(join(dir, 'win-primary'))
  })
})

// Compile the patched Game Mode methods against a fixture with a fake clock and
// fake timers, then run `main` against them.
function runGameHarness({ dir, source }, main) {
  const server = readFileSync(join(source, 'src/lib/server/Server.cpp'), 'utf8')
  const filter = readFileSync(join(source, 'src/lib/server/InputFilter.cpp'), 'utf8')
  const handler = cppMethod(server, 'void Server::handleLockCursorToComputerEvent(')
  const stop = cppMethod(server, 'void Server::stopRelativeMoves()')
  const options = cppMethod(server, 'void Server::processOptions()')
  const move = cppMethod(server, 'void Server::onMouseMoveSecondary(')
  // Everything after this point is the unchanged absolute path.
  const relative = `${move.slice(0, move.indexOf('  // save old position'))} ++absolute; }`
  // The destructor's own lines for merged motion, between these two statements.
  const destructor = cppMethod(server, 'Server::~Server()')
  const drop = destructor.slice(
    destructor.indexOf('stopSwitch();') + 'stopSwitch();'.length,
    destructor.indexOf('  try {'),
  )
  const perform = cppMethod(filter, 'void InputFilter::LockCursorToComputerAction::perform(')
  const merge = [
    'void Server::addDdcGameMotion(',
    'void Server::flushDdcGameMotion(',
    'void Server::onMouseDown(',
  ].map((signature) => cppMethod(server, signature))
  const states = (file, name) =>
    readFileSync(join(source, `src/lib/server/${file}.h`), 'utf8').match(
      new RegExp(`enum ${name}\\s*\\{[^}]*kDdcGameOn[^}]*\\};`),
    )[0]
  const harness = `
#include <cassert>
#include <cstdint>
#include <cstdio>
#include <functional>
#include <map>
#include <string>
#include <vector>
static int64_t testNow=1000000000;
#define DDC_MOTION_NOW() testNow
#include "server/DdcGameMotion.h"
constexpr int64_t ms=1000000;
using Lines=std::vector<std::string>;
static Lines lines;
template <class... A> void record(const char *format, A... args) {
  char text[256]; std::snprintf(text, sizeof text, format, args...); lines.push_back(text); }
void record(const char *text) { lines.push_back(text); }
#define LOG_INFO(...) record(__VA_ARGS__)
#define LOG_VERBOSE(...) ((void)0)
#define LOG_ERR(...) ((void)0)
enum class EventTypes { ServerLockCursorToComputer, Timer };
struct Event { void *data; enum class EventFlags { DeliverImmediately };
  explicit Event(void *d) : data(d) {}
  Event(EventTypes, void *, void *d, EventFlags) : data(d) {}
  void *getData() const { return data; } void *getTarget() const { return nullptr; } };
struct BaseClientProxy { int moves=0, deltas=0, x=0, y=0, dx=0, dy=0;
  void getShape(int32_t &ax, int32_t &ay, int32_t &aw, int32_t &ah) const { ax=100; ay=0; aw=800; ah=600; }
  void mouseMove(int32_t nx, int32_t ny) { ++moves; x=nx; y=ny; order+='w'; }
  std::string order;
  void mouseRelativeMove(int32_t rx, int32_t ry) { ++deltas; dx=rx; dy=ry; order+='m'; }
  void mouseDown(int) { order+='d'; }
  void reconfigure(uint32_t) {} };
using OptionID=uint32_t; using OptionValue=int32_t;
enum : uint32_t { kOptionComputerSwitchDelay, kOptionComputerSwitchTwoTap, kOptionRelativeMouseMoves,
  kOptionDefaultLockToComputerState, kOptionDisableLockToComputer, kOptionClipboardSharing,
  kOptionClipboardSharingSize };
struct Config { using ScreenOptions=std::map<uint32_t,int32_t>; ScreenOptions all;
  const ScreenOptions *getOptions(const std::string &) const { return &all; } };
struct Settings { static int networkProtocol() { return 0; } };
struct EventQueueTimer { double seconds; };
struct Timers { int alive=0; double seconds=0; std::function<void(const Event &)> handler;
  EventQueueTimer *newOneShotTimer(double s, void *) { ++alive; seconds=s; return new EventQueueTimer{s}; }
  void deleteTimer(EventQueueTimer *t) { --alive; delete t; }
  template <class F> void addHandler(EventTypes, void *, F f) { handler=f; }
  void removeHandler(EventTypes, void *) { handler=nullptr; }
  void fire() { auto h=handler; assert(h); h(Event(nullptr)); } };
using ButtonID=int;
struct Server {
  Timers timers, *m_events=&timers; DdcGameMotion m_ddcMotion;
  EventQueueTimer *m_ddcMotionTimer=nullptr;
  void addDdcGameMotion(int32_t, int32_t); void flushDdcGameMotion(); void onMouseDown(ButtonID);
  void dropDdcMotion();
  struct LockCursorToComputerInfo { ${states('Server', 'State')}
    State m_state; explicit LockCursorToComputerInfo(State s) : m_state(s) {} };
  BaseClientProxy *m_active, *m_primaryClient; Config *m_config;
  bool m_relativeMoves=false, m_ddcGameMode=false, m_ddcGameKeyDown=false, m_lockedToComputer=false;
  bool m_defaultLockToComputerState=false, m_disableLockToComputer=false, m_enableClipboard=true;
  int32_t m_x=0, m_y=0, m_xDelta=0, m_yDelta=0, m_xDelta2=0, m_yDelta2=0, absolute=0, m_protocol=0;
  double m_switchWaitDelay=0, m_switchTwoTapDelay=0; size_t m_maximumClipboardSize=0;
  Server(BaseClientProxy *a, BaseClientProxy *p, Config *c) : m_active(a), m_primaryClient(p), m_config(c) {}
  std::string getName(const BaseClientProxy *) const { return "peer"; }
  uint32_t getActivePrimarySides() const { return 0; }
  bool isLockedToComputerServer() const { return m_lockedToComputer; }
  void stopSwitchWait() {} void stopSwitchTwoTap() {}
  void handleLockCursorToComputerEvent(const Event &);
  void stopRelativeMoves(); void processOptions(); void onMouseMoveSecondary(int32_t, int32_t);
};
struct Queue { Server *server; void addEvent(const Event &e) { server->handleLockCursorToComputerEvent(e);
  delete static_cast<Server::LockCursorToComputerInfo *>(e.data); } };
struct InputFilter { struct LockCursorToComputerAction { ${states('InputFilter', 'Mode')}
  Mode m_mode; Queue *m_events; void perform(const Event &); }; };
${handler}
${stop}
${options}
${relative}
${merge.join('\n')}
${perform}
void Server::dropDdcMotion() { using enum EventTypes; ${drop} }
using A=InputFilter::LockCursorToComputerAction;
${main}
`
  writeFileSync(join(dir, 'game.cpp'), harness)
  execFileSync('clang++', [
    '-std=c++20',
    '-Wall',
    '-Wextra',
    '-Werror',
    '-I',
    join(source, 'src/lib'),
    join(dir, 'game.cpp'),
    '-o',
    join(dir, 'game'),
  ])
  execFileSync(join(dir, 'game'))
}

test('game mode sends motion as deltas only while it is on and never outlives the lock', () => {
  patchedFixture(({ dir, source }) => {
    runGameHarness(
      { dir, source },
      `
int main() {
  BaseClientProxy mac, peer; Config config; config.all[kOptionRelativeMouseMoves]=0;
  Server server(&peer, &mac, &config); Queue queue{&server};
  auto act=[&](A::Mode mode) { lines.clear(); A{mode, &queue}.perform(Event(nullptr)); return lines; };
  const Lines gameOn{"ddc game mode on"}, pressed{"ddc game mode hotkey pressed"},
    locked{"cursor locked to current computer"}, unlocked{"cursor unlocked from current computer"},
    gameOff{"ddc game mode off", unlocked[0]}, fromUnlocked{gameOn[0], locked[0]};
  // The edge lock alone keeps sending positions.
  act(A::kOn); server.onMouseMoveSecondary(3,4); assert(server.absolute==1 && peer.deltas==0);
  // Game mode sends motion, and a repeated command is confirmed too.
  assert(act(A::kDdcGameOn)==gameOn); assert(act(A::kDdcGameOn)==gameOn);
  server.onMouseMoveSecondary(-5,9);
  assert(peer.deltas==1 && peer.dx==-5 && peer.dy==9 && server.absolute==1);
  // A layout reload applies the option, which stays off, and keeps game mode.
  server.processOptions(); assert(server.m_ddcGameMode && server.m_lockedToComputer && peer.moves==0);
  testNow+=8*ms;
  server.onMouseMoveSecondary(1,1); assert(peer.deltas==2);
  // The hotkey only reports, once however long it is held.
  assert(act(A::kDdcGamePressed)==pressed); assert(act(A::kDdcGamePressed).empty());
  assert(act(A::kDdcGameReleased).empty()); assert(act(A::kDdcGamePressed)==pressed);
  assert(server.m_ddcGameMode && server.m_lockedToComputer);
  // An explicit lock state ends it; the position is settled once.
  assert(act(A::kOff)==gameOff); assert(peer.moves==1 && peer.x==500 && peer.y==300);
  assert(act(A::kOn)==locked); server.onMouseMoveSecondary(1,1);
  assert(server.absolute==2 && peer.deltas==2);
  assert(act(A::kOff)==unlocked); assert(peer.moves==1);
  // It brings the lock with it, and nothing is warped while on the provider.
  server.m_active=&mac; assert(act(A::kDdcGameOn)==fromUnlocked); assert(server.m_lockedToComputer);
  server.onMouseMoveSecondary(1,1); assert(mac.deltas==0);
  assert(act(A::kOff)==gameOff); assert(mac.moves==0);
}
`,
    )
    // The client is never told: it would restore an old position on entry.
    const server = readFileSync(join(source, 'src/lib/server/Server.cpp'), 'utf8')
    assert.doesNotMatch(cppMethod(server, 'void Server::sendOptions('), /GameMode/)
  })
})

test('game mode merges motion for 8 ms without losing or reordering any of it', () => {
  patchedFixture(({ dir, source }) => {
    runGameHarness(
      { dir, source },
      `
int main() {
  BaseClientProxy mac, peer, other; Config config; config.all[kOptionRelativeMouseMoves]=1;
  Server server(&peer, &mac, &config); Queue queue{&server};
  auto act=[&](A::Mode mode) { A{mode, &queue}.perform(Event(nullptr)); };
  // Starts 1 ms after a send, so the motion is pending with a running timer.
  auto hold=[&](int32_t dx) { server.onMouseMoveSecondary(1,0); testNow+=1*ms;
    server.onMouseMoveSecondary(dx,0); assert(server.timers.alive==1); peer.order=""; };
  // Relative moves and the lock without game mode send every motion at once.
  server.processOptions(); act(A::kOn);
  server.onMouseMoveSecondary(1,2); server.onMouseMoveSecondary(3,4);
  assert(peer.deltas==2 && peer.dx==3 && peer.dy==4 && server.timers.alive==0);
  // Within 8 ms motion is added up; the timer sends what is left.
  act(A::kDdcGameOn); testNow+=20*ms; peer.deltas=0;
  server.onMouseMoveSecondary(1,2); assert(peer.deltas==1 && server.timers.alive==0);
  testNow+=3*ms; server.onMouseMoveSecondary(1,2); testNow+=1*ms; server.onMouseMoveSecondary(1,-5);
  assert(peer.deltas==1 && server.timers.alive==1 && server.timers.seconds>0.0049 && server.timers.seconds<0.0051);
  testNow+=4*ms; server.timers.fire();
  assert(peer.deltas==2 && peer.dx==2 && peer.dy==-3 && server.timers.alive==0 && !server.timers.handler);
  // A busy queue never runs timers: the next motion sends once 8 ms are over.
  testNow+=2*ms; server.onMouseMoveSecondary(4,0); testNow+=6*ms; server.onMouseMoveSecondary(5,0);
  assert(peer.deltas==3 && peer.dx==9 && server.timers.alive==0);
  // A click comes after the motion made before it.
  testNow+=20*ms; hold(7); server.onMouseDown(1);
  assert(peer.order=="md" && peer.dx==7 && server.timers.alive==0 && !server.timers.handler);
  // A warp from a layout reload that turns relative moves off comes after it too.
  testNow+=20*ms; hold(8); config.all[kOptionRelativeMouseMoves]=0; server.processOptions();
  assert(peer.order=="mw" && peer.dx==8 && server.timers.alive==0);
  // So does the one that ends game mode, and later motion is positions again.
  testNow+=20*ms; hold(6); act(A::kOff);
  assert(peer.order=="mw" && peer.dx==6 && server.timers.alive==0);
  // A client that goes away drops its pending motion, for good.
  act(A::kDdcGameOn); testNow+=20*ms; hold(9); server.m_active=&mac;
  testNow+=8*ms; server.timers.fire();
  assert(peer.order=="" && mac.order=="" && server.timers.alive==0);
  server.m_active=&other; testNow+=20*ms; server.onMouseMoveSecondary(2,0);
  assert(other.order=="m" && other.dx==2);
  // The destructor deletes a running timer and its handler without sending.
  server.m_active=&peer; testNow+=20*ms; hold(3); server.dropDdcMotion();
  assert(peer.order=="" && server.timers.alive==0 && !server.timers.handler);
  assert(server.m_ddcMotionTimer==nullptr);
}
`,
    )
    // Keys, buttons, the wheel and switching screens send pending motion first.
    const server = readFileSync(join(source, 'src/lib/server/Server.cpp'), 'utf8')
    for (const input of [
      'onKeyDown',
      'onKeyUp',
      'onKeyRepeat',
      'onMouseDown',
      'onMouseUp',
      'onMouseWheel',
      'switchComputer',
    ])
      assert.match(cppMethod(server, `void Server::${input}(`), /\{\n {2}flushDdcGameMotion\(\);/)
  })
})

test('mac hotkeys ignore Caps Lock; other modifiers stay exact and typing keeps its state', () => {
  patchedFixture(({ dir, source }) => {
    const mac = readFileSync(join(source, 'src/lib/platform/OSXComputer.mm'), 'utf8')
    const keyState = readFileSync(join(source, 'src/lib/platform/OSXKeyState.cpp'), 'utf8')
    const computerMethods = [
      'uint32_t OSXComputer::registerHotKey(',
      'bool OSXComputer::onKey(',
      'OSXComputer::HotKeyItem::HotKeyItem(uint32_t keycode',
      'OSXComputer::HotKeyItem::HotKeyItem(EventHotKeyRef ref',
      'bool OSXComputer::HotKeyItem::operator<(',
      'CGEventRef OSXComputer::handleCGInputEvent(',
    ].map((signature) => cppMethod(mac, signature))
    const keyStateMethods = [
      'KeyModifierMask OSXKeyState::mapModifiersFromOSX(',
      'KeyModifierMask OSXKeyState::mapModifiersToCarbon(',
      'bool OSXKeyState::mapDeskflowHotKeyToMac(',
      'void OSXKeyState::handleModifierKeys(',
      'void OSXKeyState::handleModifierKey(',
    ].map((signature) => cppMethod(keyState, signature))
    // Only memory is used: no event tap, system hotkey or key event is created.
    // The numeric values are those of the macOS SDK.
    const harness = `
#include <cassert>
#include <cstdint>
#include <map>
#include <utility>
#include <vector>
#include "deskflow/KeyTypes.h"
#define LOG_VERBOSE(...) ((void)0)
#define LOG_DEBUG(...) ((void)0)
#define LOG_INFO(...) ((void)0)
#define LOG_WARN(...) ((void)0)
#define LOG_ERR(...) ((void)0)
enum CGEventType { NX_NULLEVENT=0,kCGEventLeftMouseDown=1,kCGEventLeftMouseUp=2,
 kCGEventRightMouseDown=3,kCGEventRightMouseUp=4,kCGEventMouseMoved=5,
 kCGEventLeftMouseDragged=6,kCGEventRightMouseDragged=7,kCGEventKeyDown=10,kCGEventKeyUp=11,
 kCGEventFlagsChanged=12,NX_SYSDEFINED=14,kCGEventScrollWheel=22,kCGEventOtherMouseDown=25,
 kCGEventOtherMouseUp=26,kCGEventOtherMouseDragged=27,kCGEventTapDisabledByTimeout=-2,
 kCGEventTapDisabledByUserInput=-1 };
using CGEventFlags=uint64_t;
enum : uint32_t { kCGEventFlagMaskAlphaShift=0x10000,kCGEventFlagMaskShift=0x20000,
 kCGEventFlagMaskControl=0x40000,kCGEventFlagMaskAlternate=0x80000,
 kCGEventFlagMaskCommand=0x100000,kCGEventFlagMaskNumericPad=0x200000 };
enum { cmdKey=1<<8,shiftKey=1<<9,alphaLock=1<<10,optionKey=1<<11,controlKey=1<<12 };
enum { kCGKeyboardEventKeycode,kCGKeyboardEventAutorepeat,kCGMouseEventButtonNumber,
 kCGScrollWheelEventDeltaAxis1,kCGScrollWheelEventDeltaAxis2 };
static const uint32_t s_shiftVK=0x38,s_controlVK=0x3b,s_altVK=0x3a,s_superVK=0x37,
 s_capsLockVK=0x39,s_numLockVK=0x47,s_osxNumLock=1<<16;
struct KeyEvent { CGEventType type; uint32_t key; CGEventFlags flags; };
using CGEventRef=KeyEvent*; using CGEventTapProxy=void*;
CGEventType CGEventGetType(CGEventRef e) { return e->type; }
CGEventFlags CGEventGetFlags(CGEventRef e) { return e->flags; }
int64_t CGEventGetIntegerValueField(CGEventRef e,int field) {
 return field==kCGKeyboardEventKeycode ? e->key : 0; }
void CGEventTapEnable(void*,bool) {}
bool isMediaKeyEvent(CGEventRef) { return false; }
using EventHotKeyRef=void*; using OSStatus=int; enum { noErr=0 };
struct EventHotKeyID { uint32_t signature,id; };
void *GetApplicationEventTarget() { return nullptr; }
OSStatus RegisterEventHotKey(uint32_t,uint32_t,EventHotKeyID,void*,int,EventHotKeyRef*) { return noErr; }
enum class EventTypes { PrimaryComputerHotkeyDown,PrimaryComputerHotkeyUp };
struct HotKeyInfo { static uint32_t alloc(uint32_t id) { return id; } };
using Hotkeys=std::vector<std::pair<EventTypes,uint32_t>>;
struct Event { EventTypes type; uint32_t id; Event(EventTypes t,void*,uint32_t i):type(t),id(i) {} };
struct Events { Hotkeys seen; void addEvent(Event e) { seen.emplace_back(e.type,e.id); } };
struct Sent { bool down; KeyID id; KeyModifierMask mask; };
struct OSXKeyState {
 using KeyIDs=std::vector<KeyID>;
 KeyModifierMask active=0; std::vector<Sent> sent;
 KeyModifierMask mapModifiersFromOSX(uint32_t) const;
 KeyModifierMask mapModifiersToCarbon(uint32_t) const;
 bool mapDeskflowHotKeyToMac(KeyID,KeyModifierMask,uint32_t&,uint32_t&) const;
 void handleModifierKeys(void*,KeyModifierMask,KeyModifierMask);
 void handleModifierKey(void*,uint32_t,KeyID,bool,KeyModifierMask);
 KeyModifierMask getActiveModifiers() const { return active; }
 int pollActiveGroup() const { return 0; }
 KeyButton getButton(KeyID key,int) const {
  return key==kKeyEscape ? 0x36 : key=='l' ? 0x26 : 0; }
 uint32_t mapKeyButtonToVirtualKey(KeyButton b) const { return b-1; }
 KeyButton mapVirtualKeyToKeyButton(uint32_t key) const { return key+1; }
 KeyButton mapKeyFromEvent(KeyIDs &ids,KeyModifierMask *mask,CGEventRef e) const {
  ids={'x'}; *mask=active; return e->key+1; }
 bool isKeyDown(KeyButton) const { return true; }
 void onKey(KeyButton,bool,KeyModifierMask mask) { active=mask; }
 void sendKeyEvent(void*,bool down,bool,KeyID id,KeyModifierMask mask,int,KeyButton) {
  sent.push_back({down,id,mask}); }
};
struct OSXComputer {
 struct HotKeyItem {
  HotKeyItem(uint32_t,uint32_t); HotKeyItem(EventHotKeyRef,uint32_t,uint32_t);
  bool operator<(const HotKeyItem&) const;
  EventHotKeyRef m_ref; uint32_t m_keycode,m_mask;
 };
 using HotKeyToIDMap=std::map<HotKeyItem,uint32_t>;
 OSXKeyState *m_keyState; Events *m_events; bool m_isOnComputer=true; void *m_eventTapPort=nullptr;
 std::map<uint32_t,HotKeyItem> m_hotKeys; std::vector<uint32_t> m_oldHotKeyIDs;
 std::map<KeyModifierMask,uint32_t> m_modifierHotKeys; HotKeyToIDMap m_hotKeyToIDMap;
 uint32_t m_activeModifierHotKey=0; KeyModifierMask m_activeModifierHotKeyMask=0;
 OSXComputer(OSXKeyState *k,Events *e):m_keyState(k),m_events(e) {}
 uint32_t registerHotKey(KeyID,KeyModifierMask); bool onKey(CGEventRef);
 KeyModifierMask getActiveModifiers() const { return m_keyState->getActiveModifiers(); }
 void *getEventTarget() const { return nullptr; }
 void onMouseButton(bool,int) {} void onMouseMove(CGEventRef) {} void onMouseWheel(int,int) {}
 int mapScrollWheelToDeskflow(int64_t v) const { return static_cast<int>(v); }
 bool checkAXPermissions() { return true; } void onMediaKey(CGEventRef) {}
 static CGEventRef handleCGInputEvent(CGEventTapProxy,CGEventType,CGEventRef,void*);
};
${keyStateMethods.join('\n')}
${computerMethods.join('\n')}
constexpr uint32_t ctrl=kCGEventFlagMaskControl,opt=kCGEventFlagMaskAlternate,
 shift=kCGEventFlagMaskShift,cmd=kCGEventFlagMaskCommand,caps=kCGEventFlagMaskAlphaShift;
constexpr auto down=EventTypes::PrimaryComputerHotkeyDown,up=EventTypes::PrimaryComputerHotkeyUp;
struct Mac {
 OSXKeyState keys; Events events; OSXComputer computer{&keys,&events};
 // Option is Super in a hotkey with a key and Alt in a modifiers-only hotkey.
 uint32_t escape=computer.registerHotKey(kKeyEscape,KeyModifierControl|KeyModifierSuper);
 uint32_t lock=computer.registerHotKey('l',KeyModifierControl|KeyModifierSuper);
 uint32_t modifiers=computer.registerHotKey(kKeyNone,KeyModifierControl|KeyModifierAlt);
 explicit Mac(bool onComputer) { computer.m_isOnComputer=onComputer; }
 void input(CGEventType type,uint32_t key,uint32_t flags) {
  KeyEvent event{type,key,flags};
  const auto passed=OSXComputer::handleCGInputEvent(nullptr,type,&event,&computer);
  assert(passed==(computer.m_isOnComputer ? &event : nullptr));
 }
 void flags(uint32_t value) { input(kCGEventFlagsChanged,0,value); }
 void press(uint32_t key,uint32_t value) { input(kCGEventKeyDown,key,value); }
 void release(uint32_t key,uint32_t value) { input(kCGEventKeyUp,key,value); }
 Hotkeys take() { return std::exchange(events.seen,{}); }
};
int main() {
 constexpr uint32_t escapeKey=0x35,lockKey=0x25,letterKey=0x07;
 for (const bool onComputer : {true,false}) {
  // Every combination of Caps Lock at the press and at each release.
  for (const uint32_t before : {0u,caps}) for (const uint32_t after : {0u,caps}) {
   Mac mac(onComputer);
   for (const auto &[key,id] : {std::pair{escapeKey,mac.escape},std::pair{lockKey,mac.lock}}) {
    mac.flags(before); mac.flags(before|ctrl); assert(mac.take().empty());
    mac.flags(before|ctrl|opt); assert((mac.take()==Hotkeys{{down,mac.modifiers}}));
    mac.press(key,before|ctrl|opt); assert((mac.take()==Hotkeys{{down,id}}));
    const auto sent=mac.keys.sent.size();
    mac.flags(after|ctrl|opt); // Caps Lock is switched while the keys are held
    assert(mac.take().empty());
    // The other computer still receives that change, and nothing else.
    assert(mac.keys.sent.size()==sent+(before!=after));
    if (before!=after) {
     const auto &change=mac.keys.sent.back();
     assert(change.id==kKeyCapsLock && change.down==(after!=0));
     assert(((change.mask&KeyModifierCapsLock)!=0)==(after!=0));
    }
    mac.release(key,after|ctrl|opt); assert((mac.take()==Hotkeys{{up,id}}));
    mac.flags(after|ctrl); assert((mac.take()==Hotkeys{{up,mac.modifiers}}));
    mac.flags(after); assert(mac.take().empty());
   }
  }
  for (const uint32_t lock : {0u,caps}) {
   Mac mac(onComputer);
   // Other modifiers are compared exactly.
   for (const uint32_t wrong : {0u,ctrl,opt,ctrl|cmd,ctrl|opt|shift,ctrl|opt|cmd}) {
    mac.press(escapeKey,lock|wrong); mac.release(escapeKey,lock|wrong);
    mac.press(lockKey,lock|wrong); mac.release(lockKey,lock|wrong);
    mac.flags(lock|wrong); mac.flags(lock); assert(mac.take().empty());
   }
   // Plain typing is no hotkey and carries the Caps Lock state unchanged.
   mac.flags(lock); mac.keys.sent.clear();
   mac.press(letterKey,lock); mac.release(letterKey,lock);
   assert(mac.take().empty() && mac.keys.sent.size()==2);
   for (const auto &key : mac.keys.sent)
    assert(key.id=='x' && key.mask==(lock ? KeyModifierCapsLock : 0));
  }
 }
}
`
    writeFileSync(join(dir, 'caps-lock.cpp'), harness)
    execFileSync('clang++', [
      '-std=c++20',
      '-Wall',
      '-Wextra',
      '-Werror',
      '-Wno-unused-parameter',
      `-I${join(source, 'src/lib')}`,
      join(dir, 'caps-lock.cpp'),
      '-o',
      join(dir, 'caps-lock'),
    ])
    execFileSync(join(dir, 'caps-lock'))
  })
})
