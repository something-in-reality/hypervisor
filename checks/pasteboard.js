// The checks' view of a named pasteboard (never the general one), through AppKit:
//   osascript -l JavaScript pasteboard.js <name> count
//   … <name> set-text <text> | get-text | wait-text <text> <seconds>
//   … <name> set-png <file> | get-png <file>
//   … <name> set-files <path>… | get-files
// `wait-text` polls every 5 ms and prints the time the pasteboard held the text, in milliseconds
// since the epoch.
ObjC.import("AppKit");

function run(argv) {
  const [name, command, ...args] = argv;
  const pasteboard = $.NSPasteboard.pasteboardWithName(name);
  const text = () => ObjC.unwrap(pasteboard.stringForType($.NSPasteboardTypeString)) || "";
  switch (command) {
    case "count":
      return String(pasteboard.changeCount);
    case "set-text":
      pasteboard.clearContents;
      pasteboard.setStringForType($(args[0]), $.NSPasteboardTypeString);
      return "";
    case "get-text":
      return text();
    case "wait-text": {
      const start = Date.now();
      while (text() !== args[0]) {
        if (Date.now() - start > Number(args[1]) * 1000) throw new Error("timed out");
        delay(0.005);
      }
      return String(Date.now());
    }
    case "set-png":
      pasteboard.clearContents;
      pasteboard.setDataForType($.NSData.dataWithContentsOfFile(args[0]), $.NSPasteboardTypePNG);
      return "";
    case "get-png": {
      const data = pasteboard.dataForType($.NSPasteboardTypePNG);
      if (data.isNil()) throw new Error("no PNG");
      data.writeToFileAtomically(args[0], true);
      return "";
    }
    case "set-files":
      pasteboard.clearContents;
      pasteboard.writeObjects($(args.map((path) => $.NSURL.fileURLWithPath(path))));
      return "";
    case "get-files": {
      const items = ObjC.unwrap(pasteboard.pasteboardItems) || [];
      return items
        .map((item) => item.stringForType($.NSPasteboardTypeFileURL))
        .filter((url) => !url.isNil())
        .map((url) => ObjC.unwrap($.NSURL.URLWithString(url).path))
        .join("\n");
    }
    default:
      throw new Error(`unknown command ${command}`);
  }
}
