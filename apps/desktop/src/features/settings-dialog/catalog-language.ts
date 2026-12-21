// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { uiText, type InterfaceLanguage } from "@/design/language.ts";
import type { Entry } from "./catalog.ts";
import { groupLabel } from "./search.ts";

const entries: Readonly<Record<string, readonly [string, string]>> = {
  "appearance.zoom": [
    "Thu phóng ứng dụng",
    "Thay đổi tỷ lệ toàn bộ ứng dụng trên thiết bị này, gồm cả dòng lệnh.",
  ],
  "terminal.weight": ["Độ đậm phông chữ", "Độ đậm của chữ thường trong dòng lệnh."],
  "terminal.boldWeight": ["Độ đậm chữ đậm", "Độ đậm khi dòng lệnh hiển thị chữ đậm."],
  "terminal.spacing": ["Khoảng cách ký tự", "Khoảng trống thêm giữa các ký tự trong dòng lệnh."],
  "terminal.scrollSpeed": ["Tốc độ cuộn", "Độ nhạy khi cuộn chuột trong dòng lệnh."],
  "appearance.uiSize": [
    "Cỡ chữ giao diện",
    "Thay đổi cỡ chữ giao diện. Cỡ chữ dòng lệnh được đặt trong mục Dòng lệnh.",
  ],
  "appearance.avatars": [
    "Hiện ảnh đại diện của kho mã",
    "Tải ảnh đại diện từ GitHub, nên GitHub biết bạn làm việc với những tổ chức nào.",
  ],
  "appearance.motion": [
    "Giảm chuyển động",
    "Chọn Hệ thống để dùng cài đặt trợ năng của hệ điều hành.",
  ],
  "notify.input": ["Cần phản hồi", "Tác nhân đặt câu hỏi hoặc yêu cầu quyền."],
  "notify.completed": ["Hoàn thành", "Tác nhân hoàn thành nhiệm vụ."],
  "notify.failed": ["Thất bại", "Tác nhân xác nhận nhiệm vụ thất bại."],
  "notify.interrupted": ["Bị gián đoạn", "Tác nhân dừng đột ngột khi đang thực hiện nhiệm vụ."],
  "notify.transfer": ["Truyền tệp", "Hoàn tất hoặc thất bại khi truyền tệp."],
  "notify.connection": ["Kết nối", "Máy chủ mất kết nối hoặc kết nối lại."],
  "notify.install": [
    "Cài đặt môi trường chạy",
    "Quá trình cài đặt môi trường chạy hoàn tất hoặc thất bại.",
  ],
  "notify.sound": ["Âm thanh", "Phát âm báo ngắn khi có thông báo."],
  "notify.os": ["Thông báo hệ thống", "Hiện thông báo trong trung tâm thông báo của hệ điều hành."],
  "notify.quiet": ["Chế độ yên lặng", "Tắt thông báo. Số lượng hoạt động vẫn được cập nhật."],
  "notify.mute": ["Tắt thông báo của máy chủ", "Tắt thông báo cho máy chủ đã chọn."],
  "agents.defaultRuntime": [
    "Môi trường chạy mặc định",
    "Chọn cách chạy phiên tác nhân mới trên máy chủ này.",
  ],
  "agents.customExecutable": [
    "Lệnh tùy chỉnh",
    "Đường dẫn đầy đủ tới tệp thực thi trên máy chủ. Để trống để ẩn lệnh tùy chỉnh trong Thẻ mới.",
  ],
  "agents.sleepAfter": [
    "Cho tác nhân nghỉ",
    "Dừng tác nhân đã hoàn thành khi không hiển thị trong khoảng thời gian này. Mở lại thẻ để tiếp tục cuộc hội thoại.",
  ],
  "workspace.onLaunch": [
    "Khi khởi động",
    "Chọn nội dung mở khi Tauminus khởi động trên thiết bị này.",
  ],
  "workspace.railLabels": [
    "Tên dưới biểu tượng",
    "Hiện tên ngắn dưới biểu tượng máy chủ khi thanh bên thu gọn.",
  ],
  "workspace.agentsRegion": [
    "Danh sách tác nhân ở thanh bên",
    "Hiện tác nhân của mọi máy chủ dưới mục Máy chủ. Thanh thu gọn luôn có nút Tác nhân.",
  ],
  "workspace.closeButton": [
    "Nút đóng",
    "Đóng xuống khay hệ thống để tiếp tục các kết nối, tác nhân, lượt truyền tệp và chuyển tiếp cổng. Khi thoát, ứng dụng yêu cầu xác nhận.",
  ],
  "workspace.minimizeButton": ["Nút thu nhỏ", "Chọn nơi hiển thị cửa sổ khi thu nhỏ."],
  "terminal.font": [
    "Phông chữ dòng lệnh",
    "Chọn phông đơn cách cho dòng lệnh trên thiết bị này. Nếu thiếu phông đã chọn, ứng dụng dùng phông dự phòng.",
  ],
  "terminal.size": ["Cỡ chữ", "Cỡ chữ từ 10 đến 20 px. Các cửa sổ dòng lệnh đang mở đổi cỡ ngay."],
  "terminal.lineHeight": ["Chiều cao dòng", "Khoảng cách giữa các dòng theo bội số của cỡ chữ."],
  "terminal.ligatures": [
    "Chữ ghép",
    "Ghép các ký tự như => và != nếu phông hỗ trợ. Tắt để xem từng ký tự của lệnh. Khi bật, dòng lệnh dùng trình kết xuất DOM.",
  ],
  "terminal.scheme": [
    "Bảng màu",
    "Theo chủ đề ứng dụng để dùng bảng màu Sáng hoặc Tối. Độ tương phản cao nâng tỷ lệ tương phản của mỗi màu lên 7.",
  ],
  "terminal.cursor": ["Kiểu con trỏ", "Hình dạng con trỏ trong dòng lệnh."],
  "terminal.cursorBlink": ["Con trỏ nhấp nháy", "Tắt để con trỏ đứng yên."],
  "terminal.scrollback": [
    "Số dòng lịch sử",
    "Giữ từ 1.000 đến 100.000 dòng cho mỗi phiên. Sau khi áp dụng, chỉ phiên mới dùng giá trị mới. Có thể đặt riêng theo máy chủ.",
  ],
  "terminal.copyOnSelect": [
    "Sao chép khi chọn",
    "Sao chép văn bản đã chọn vào bảng nhớ tạm của hệ thống.",
  ],
  "terminal.paste": [
    "Dán nhiều dòng",
    "Chọn có cần xem đích và xác nhận trước khi dán nhiều dòng hay không. Máy chủ sản xuất luôn yêu cầu xác nhận.",
  ],
  "terminal.clipboard": [
    "Quyền dùng bảng nhớ tạm (OSC 52)",
    "Cho phép phiên đọc hoặc ghi bảng nhớ tạm qua OSC 52. Mặc định từ chối. Có thể đặt riêng theo máy chủ.",
  ],
  "terminal.bell": [
    "Chuông dòng lệnh",
    "Chọn hành động khi có chuông trong phiên. Có thể đặt riêng theo máy chủ.",
  ],
  "terminal.historySuggestions": [
    "Gợi ý từ lịch sử",
    "Hiện gợi ý ngay trên dòng nhập từ lịch sử và đoạn lệnh của máy chủ trong bash và sh.",
  ],
  "terminal.shellIntegration": [
    "Tích hợp shell",
    "Đánh dấu dấu nhắc và kết quả lệnh khi shell cung cấp chúng. Áp dụng cho phiên mở sau đó. Có thể đặt riêng theo máy chủ.",
  ],
  "connections.autoReconnect": [
    "Tự kết nối lại",
    "Thử lại sau khi mất kết nối, với thời gian chờ tăng dần. Khi tắt, bạn cần chọn Kết nối lại.",
  ],
  "connections.timeout": [
    "Thời gian chờ kết nối",
    "Thời gian chờ một lần kết nối, từ 5 đến 120 giây.",
  ],
  "connections.keepalive": [
    "Khoảng cách giữa các lần kiểm tra kết nối",
    "Số giây giữa các lần thăm dò khi kết nối không có lưu lượng, từ 0 đến 300. Đặt 0 để tắt.",
  ],
  "connections.jump": [
    "Máy chủ trung gian",
    "Nhập các máy chủ theo cú pháp ProxyJump, ví dụ ops@bastion:2222. Chỉ dùng khi máy chủ đích chưa có tuyến riêng.",
  ],
  "connections.identity": [
    "Danh tính đăng nhập",
    "ID danh tính trong kho bí mật sẽ được cung cấp cho mọi máy chủ chưa có danh tính riêng. Hãy chọn danh tính phù hợp với tất cả. Để trống để dùng cách đăng nhập của máy chủ hoặc SSH agent.",
  ],
  "vault.idleMinutes": [
    "Tự khóa kho bí mật",
    "Khóa kho sau 1 đến 1.440 phút không hoạt động, kể cả thời gian thiết bị ngủ.",
  ],
  "files.hidden": [
    "Hiện tệp ẩn",
    "Hiện cả tệp bắt đầu bằng dấu chấm và thư mục ẩn trong cây tệp dự án.",
  ],
  "files.open": ["Thao tác mở tệp", "Chọn nhấp một lần hoặc hai lần để mở tệp trong cây dự án."],
  "files.preview": [
    "Mở tệp dự án bằng",
    "Mở trong trình soạn thảo hoặc xem trước ở chế độ chỉ đọc.",
  ],
  "files.wrap": [
    "Ngắt dòng trong trình soạn thảo",
    "Tự xuống dòng khi văn bản dài hơn chiều rộng trình soạn thảo.",
  ],
  "files.tabSize": [
    "Thụt lề",
    "Dùng kiểu thụt lề được phát hiện trong tệp hoặc chọn số khoảng trắng cho tệp mở sau đó.",
  ],
  "files.destination": [
    "Thư mục đích mặc định",
    "Thư mục cục bộ để tải tệp về. Để trống để dùng thư mục cá nhân.",
  ],
  "files.concurrent": [
    "Số lượt truyền đồng thời",
    "Chạy từ 1 đến 8 lượt truyền cùng lúc trên thiết bị. Mỗi lượt dùng một phiên trên máy chủ, vốn có giới hạn số phiên. Giảm giá trị này không ngắt lượt đang chạy.",
  ],
  "history.enabled": [
    "Ghi lịch sử lệnh",
    "Lưu lệnh và kết quả trên máy tính này. Có thể tắt riêng theo máy chủ.",
  ],
  "history.retentionDays": [
    "Số ngày giữ lịch sử lệnh",
    "Giữ lệnh trong số ngày đã chọn. Đặt 0 để giữ đến khi đạt giới hạn lưu trữ.",
  ],
  "files.historyKeep": [
    "Số lượt truyền giữ trong lịch sử",
    "Giữ từ 0 đến 200 lượt đã hoàn tất sau khi xem. Tối đa 1.000 lượt thất bại giữ nguyên lý do và nút Thử lại cho đến khi bạn thử lại, hủy hoặc xóa. Xóa lịch sử chỉ xóa các dòng trong danh sách.",
  ],
  "files.autoSave": [
    "Tự động lưu",
    "Lưu sau khi bạn ngừng nhập 900 ms. Tệp chỉ đọc, tệp trên máy chủ sản xuất hoặc được bảo vệ, và tệp có lần lưu gần nhất thất bại đều cần lưu thủ công.",
  ],
  "agents.customArgs": [
    "Đối số khởi chạy lệnh tùy chỉnh",
    'Nhập một mảng JSON, ví dụ ["--model", "my model"]. Mỗi phần tử là một đối số cho lần khởi chạy tiếp theo.',
  ],
  "agents.claudeArgs": [
    "Đối số khởi chạy Claude Code",
    'Nhập một mảng JSON, ví dụ ["--model", "my model"]. Mỗi phần tử là một đối số cho lần khởi chạy tiếp theo.',
  ],
  "agents.codexArgs": [
    "Đối số khởi chạy Codex",
    'Nhập một mảng JSON, ví dụ ["--model", "my model"]. Mỗi phần tử là một đối số cho lần khởi chạy tiếp theo.',
  ],
  "agents.opencodeArgs": [
    "Đối số khởi chạy OpenCode",
    'Nhập một mảng JSON, ví dụ ["--model", "my model"]. Mỗi phần tử là một đối số cho lần khởi chạy tiếp theo.',
  ],
  "agents.geminiArgs": [
    "Đối số khởi chạy Gemini CLI",
    'Nhập một mảng JSON, ví dụ ["--model", "my model"]. Mỗi phần tử là một đối số cho lần khởi chạy tiếp theo.',
  ],
};
const options: Readonly<Record<string, string>> = {
  "Plain PTY": "PTY thông thường",
  "Restore last workspace": "Khôi phục không gian làm việc gần nhất",
  "New local terminal": "Mở phiên dòng lệnh cục bộ mới",
  "Close to tray": "Đóng xuống khay hệ thống",
  Taskbar: "Thanh tác vụ",
  Tray: "Khay hệ thống",
  "Follow app theme": "Theo chủ đề ứng dụng",
  "High contrast": "Độ tương phản cao",
  Block: "Khối",
  Bar: "Vạch đứng",
  Underline: "Gạch dưới",
  "Ask first": "Hỏi trước",
  "Paste without asking": "Dán không hỏi",
  Deny: "Từ chối",
  "Allow write only": "Chỉ cho phép ghi",
  "Allow read and write": "Cho phép đọc và ghi",
  "Mark the tab": "Đánh dấu thẻ",
  Sound: "Âm thanh",
  Off: "Tắt",
  "Single click": "Nhấp một lần",
  "Double click": "Nhấp hai lần",
  Editor: "Trình soạn thảo",
  "Read-only preview": "Xem trước chỉ đọc",
  "2 spaces": "2 khoảng trắng",
  "4 spaces": "4 khoảng trắng",
  "Detect from file": "Phát hiện từ tệp",
  "After a short delay": "Sau một khoảng ngắn",
  "15 minutes": "15 phút",
  "30 minutes": "30 phút",
  "1 hour": "1 giờ",
};

export function translatedCatalog(
  catalog: readonly Entry[],
  language: InterfaceLanguage,
): readonly Entry[] {
  if (language === "en") return catalog;
  return catalog.map((entry) => {
    const translated = entries[entry.id];
    const label = translated?.[0] ?? uiText(language, entry.label);
    const description = translated?.[1] ?? uiText(language, entry.description);
    const choices = entry.optionLabels;
    return {
      ...entry,
      label,
      description,
      ...(choices
        ? {
            optionLabels: Object.fromEntries(
              Object.entries(choices).map(([value, text]) => [
                value,
                options[text] ?? uiText(language, text),
              ]),
            ),
          }
        : {}),
      keywords: [entry.keywords, entry.label, uiText(language, groupLabel(entry.group))].join(" "),
    };
  });
}
