// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { createContext, useContext } from "react";

export type InterfaceLanguage = "en" | "vi";
export const LanguageContext = createContext<InterfaceLanguage>("en");

// Only translate application-owned messages. Host names, paths and terminal data are user content.
const vietnamese: Readonly<Record<string, string>> = {
  "Open start screen": "Mở màn hình bắt đầu",
  "Back to": "Quay lại",
  "Workspace views": "Các màn hình làm việc",
  "need input": "cần phản hồi",
  "needs input": "cần phản hồi",
  "Interface language": "Ngôn ngữ giao diện",
  "Settings, navigation and common actions are available in Vietnamese. Other screens use English.":
    "Tiếng Việt có trong phần cài đặt, điều hướng và các thao tác thường dùng. Các màn hình khác dùng tiếng Anh.",
  "Appearance & preferences": "Giao diện",
  "Workspace & navigation": "Không gian làm việc và điều hướng",
  Terminal: "Dòng lệnh",
  "Connections & hosts": "Kết nối và máy chủ",
  "Agents & sessions": "Tác nhân và phiên",
  "Files & transfers": "Tệp và truyền tải",
  Notifications: "Thông báo",
  "Keyboard shortcuts": "Phím tắt",
  "Security, vault & sync": "Bảo mật, kho bí mật và đồng bộ",
  "History & recordings": "Lịch sử và bản ghi",
  "Updates & dependencies": "Cập nhật và thành phần phụ thuộc",
  "About & diagnostics": "Thông tin và chẩn đoán",
  Settings: "Cài đặt",
  "Settings groups": "Nhóm cài đặt",
  "Settings scope": "Phạm vi cài đặt",
  "Search settings": "Tìm cài đặt",
  "Search all settings": "Tìm trong tất cả cài đặt",
  Scope: "Phạm vi",
  "App: This computer and synced devices": "Ứng dụng: máy tính này và các thiết bị đồng bộ",
  "App scope. Hosts inherit these values unless they override them.":
    "Các giá trị này áp dụng cho ứng dụng. Máy chủ dùng giá trị riêng nếu đã được thiết lập.",
  Theme: "Chủ đề",
  "System follows the OS setting and changes with it.":
    "Chọn Hệ thống để tự động đổi theo chủ đề của hệ điều hành.",
  System: "Hệ thống",
  Dark: "Tối",
  Light: "Sáng",
  "Interface font": "Phông chữ giao diện",
  "Used for menus, labels and dialogs. Separate from the terminal font.":
    "Phông chữ dùng cho menu, nhãn và hộp thoại. Phông chữ dòng lệnh được đặt riêng.",
  "Interface text size": "Cỡ chữ giao diện",
  Small: "Nhỏ",
  Default: "Mặc định",
  Large: "Lớn",
  Density: "Mật độ hiển thị",
  "Row and control height in lists, tabs and menus.":
    "Chiều cao của hàng và nút điều khiển trong danh sách, thẻ và menu.",
  Compact: "Thu gọn",
  Comfortable: "Rộng rãi",
  Reduce: "Giảm",
  "Full motion": "Đầy đủ",
  "Show repository avatars": "Hiện ảnh đại diện của kho mã",
  "Applies now": "Có hiệu lực ngay",
  "Applies after Apply": "Có hiệu lực khi nhấn Áp dụng",
  "Applies in new sessions": "Có hiệu lực trong phiên mới",
  "Applies after reconnecting": "Có hiệu lực khi kết nối lại",
  "Applies after restarting Tauminus": "Có hiệu lực khi khởi động lại Tauminus",
  Syncs: "Được đồng bộ",
  "This device only": "Chỉ trên thiết bị này",
  "Stored on the host": "Lưu trên máy chủ",
  "Set in App": "Đã đặt cho ứng dụng",
  "Set on this device": "Đã đặt trên thiết bị này",
  "Inherited from App": "Kế thừa từ ứng dụng",
  "Inherited from App (default)": "Kế thừa từ ứng dụng (mặc định)",
  "Nothing changed in this group": "Nhóm này chưa có thay đổi",
  "Reset group": "Đặt lại nhóm",
  "Reset overrides": "Đặt lại giá trị riêng",
  Reset: "Đặt lại",
  "Confirm reset": "Xác nhận đặt lại",
  Cancel: "Hủy",
  Close: "Đóng",
  Back: "Quay lại",
  "Back to More": "Quay lại mục Thêm",
  Apply: "Áp dụng",
  Discard: "Bỏ thay đổi",
  "Loading settings": "Đang tải cài đặt",
  "Not applied yet": "Chưa áp dụng",
  Agents: "Tác nhân",
  Hosts: "Máy chủ",
  More: "Thêm",
  Files: "Tệp",
  Changes: "Thay đổi",
  Ports: "Cổng",
  Transfers: "Truyền tệp",
  Preview: "Xem trước",
  "Host tools": "Công cụ máy chủ",
  "Session sharing": "Chia sẻ phiên",
  Start: "Bắt đầu",
  "Start screen": "Màn hình bắt đầu",
  Quit: "Thoát",
  "Quit Tauminus": "Thoát Tauminus",
  "Open Settings": "Mở cài đặt",
  "This computer": "Máy tính này",
  "No project": "Chưa chọn dự án",
  "Primary navigation": "Điều hướng chính",
  App: "Ứng dụng",
  "Add host": "Thêm máy chủ",
  "Search commands": "Tìm lệnh",
};

export function uiText(language: InterfaceLanguage, message: string): string {
  return language === "vi" && Object.hasOwn(vietnamese, message)
    ? (vietnamese[message] ?? message)
    : message;
}

export function useUiText(): (message: string) => string {
  const language = useContext(LanguageContext);
  return (message) => uiText(language, message);
}
