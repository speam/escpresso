// objc 0.2's class!/msg_send! macros emit a `cargo-clippy` cfg that newer
// rustc flags as unexpected; the warning is harmless, silence it.
#![allow(unexpected_cfgs)]

use anyhow::Result;
use codepage_437::{BorrowFromCp437, CP437_CONTROL};
use eframe::egui;
use encoding_rs::Encoding;
use qrcode::{Color as QrColor, QrCode};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const ESC: u8 = 0x1B;
const GS: u8 = 0x1D;
const FS: u8 = 0x1C;
const DLE: u8 = 0x10;
const LF: u8 = 0x0A;
const FF: u8 = 0x0C;
const CR: u8 = 0x0D;
const HT: u8 = 0x09;
const CAN: u8 = 0x18;
const DC2: u8 = 0x12;
const SOH: u8 = 0x01;
const STX: u8 = 0x02;
const ETX: u8 = 0x03;
const EOT: u8 = 0x04;
const ENQ: u8 = 0x05;
const ACK: u8 = 0x06;
const BEL: u8 = 0x07;
const BS: u8 = 0x08;
const VT: u8 = 0x0B;
const SO: u8 = 0x0E;
const SI: u8 = 0x0F;
const DC1: u8 = 0x11;
const DC3: u8 = 0x13;
const DC4: u8 = 0x14;
const ETB: u8 = 0x17;
const RS: u8 = 0x1E;

#[derive(Debug, Clone, Copy, PartialEq)]
enum PaperSize {
    Size58mm,
    Size80mm,
}

impl PaperSize {
    fn width_px(&self) -> f32 {
        // Printable area width (print head), not full paper
        // 80mm paper: 72mm print head = 576 dots (48 cols * 12 dots)
        // 58mm paper: 48mm print head = 384 dots (32 cols * 12 dots)
        (self.chars_per_line() as f32) * 12.0
    }

    fn chars_per_line(&self) -> usize {
        match self {
            PaperSize::Size58mm => 32,
            PaperSize::Size80mm => 48,
        }
    }

    fn label(&self) -> &str {
        match self {
            PaperSize::Size58mm => "58mm",
            PaperSize::Size80mm => "80mm",
        }
    }
}

#[derive(Debug, Clone)]
enum ReceiptElement {
    Text {
        content: String,
        bold: bool,
        underline: bool,
        double_width: bool,
        double_height: bool,
        inverted: bool,
        alignment: Alignment,
        density: u8,
        offset: u16,
        left_margin: u16,
        character_spacing: u8,
        double_strike: bool,
        font: u8,
        print_area_width: u16,
    },
    RasterImage {
        width: usize, // Width in pixels (for display)
        height: usize,
        data: Vec<u8>,
        offset: u16,
        density: u8,
        alignment: Alignment,
        bytes_per_line: usize, // Actual bytes per line from command (for data reading)
        print_area_width: u16,
    },
    QrCode {
        data: String,
        size: usize,
        alignment: Alignment,
        offset: u16,
        print_area_width: u16,
    },
    PaperCut {
        cut_type: String,
    },
    CashDrawer {
        pin: u8,
        on_time: u8,
        off_time: u8,
    },
    Separator,
    FormFeed,
}

#[derive(Debug, Clone)]
enum Alignment {
    Left,
    Center,
    Right,
}

#[derive(Debug)]
struct PrinterState {
    bold: bool,
    underline: bool,
    double_width: bool,
    double_height: bool,
    inverted: bool,
    alignment: Alignment,
    print_density: u8,
    encoding: &'static Encoding,
    code_page: u8,
    horizontal_offset: u16,
    left_margin: u16,
    print_area_width: u16,
    line_spacing: u8,
    character_spacing: u8,
    double_strike: bool,
    font: u8, // 0=Font A, 1=Font B, etc.
}

impl Default for PrinterState {
    fn default() -> Self {
        Self {
            bold: false,
            underline: false,
            double_width: false,
            double_height: false,
            inverted: false,
            alignment: Alignment::Left,
            print_density: 4,
            encoding: encoding_rs::UTF_8,
            code_page: 0,
            horizontal_offset: 0,
            left_margin: 0,
            print_area_width: 0, // 0 = use default (full width)
            line_spacing: 30,    // Default: 1/6 inch = ~30 dots at 203 DPI
            character_spacing: 0,
            double_strike: false,
            font: 0, // Default: Font A
        }
    }
}

struct EscPosRenderer {
    state: PrinterState,
    current_line: Vec<u8>, // Store raw bytes, decode using current encoding when flushing
    debug: bool,
    buffer: Vec<u8>,
    elements: Vec<ReceiptElement>,
    in_command_sequence: bool,
    qr_data: Vec<u8>,
    qr_size: u8,
    qr_error_correction: u8,
    response_queue: Vec<u8>,
    last_was_binary: bool, // Track if last command was binary (raster, etc.)
}

impl EscPosRenderer {
    fn new(debug: bool) -> Self {
        Self {
            state: PrinterState::default(),
            current_line: Vec::new(),
            debug,
            buffer: Vec::new(),
            elements: Vec::new(),
            in_command_sequence: false,
            qr_data: Vec::new(),
            qr_size: 3,
            qr_error_correction: 0,
            response_queue: Vec::new(),
            last_was_binary: false,
        }
    }

    fn log_debug(&self, msg: &str) {
        if self.debug {
            eprintln!("[DEBUG] {}", msg);
        }
    }

    fn take_elements(&mut self) -> Vec<ReceiptElement> {
        std::mem::take(&mut self.elements)
    }

    fn take_responses(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.response_queue)
    }

    fn process_data(&mut self, new_data: &[u8]) -> Result<()> {
        self.buffer.extend_from_slice(new_data);

        let mut i = 0;
        let data = self.buffer.clone();

        while i < data.len() {
            let byte = data[i];
            let start_pos = i;

            match byte {
                DLE => {
                    // Enter command sequence - block text accumulation
                    self.in_command_sequence = true;
                    // DLE commands (real-time status, etc.)
                    i += 1;
                    if i >= data.len() {
                        i = start_pos;
                        break;
                    }
                    let subcmd = data[i];
                    i += 1;
                    match subcmd {
                        0x04 | 0x05 => {
                            // DLE EOT, DLE ENQ - real-time status
                            if i < data.len() {
                                let _n = data[i];
                                i += 1;

                                // Queue status response: 0x12 = online, no errors
                                // Bit format: 00010010
                                //   Bit 3 = 1: Paper present
                                //   Bit 4 = 1: Online
                                self.response_queue.push(0x12);
                                self.log_debug(
                                    "DLE EOT/ENQ: queued status response 0x12 (online, no errors)",
                                );
                            }
                        }
                        0x14 => {
                            // DLE DC4 - real-time commands
                            if i + 1 < data.len() {
                                i += 2;
                            }
                        }
                        _ => {}
                    }
                    // Command processed - allow text accumulation again
                    self.in_command_sequence = false;
                }
                CAN => {
                    // Cancel print data in page mode
                    i += 1;
                }
                DC2 => {
                    // DC2 - Cancel bold OR DC2 # n (print density for zj-58)
                    i += 1;
                    if i < data.len() && data[i] == b'#' {
                        // DC2 # n - Set print density (zj-58 CUPS driver)
                        i += 1;
                        if i < data.len() {
                            let density = data[i];
                            self.state.print_density = (density / 32).min(8); // Map 0-255 to 0-8
                            self.log_debug(&format!("DC2 #: print density={}", density));
                            i += 1;
                        }
                    } else {
                        // Standard DC2 - Cancel bold
                        self.state.bold = false;
                    }
                }
                DC1 => {
                    // DC1 / XON - Device control / flow control
                    i += 1;
                }
                DC3 => {
                    // DC3 / XOFF - Device control / flow control
                    i += 1;
                }
                DC4 => {
                    // DC4 - Device control (standalone, not DLE DC4)
                    i += 1;
                }
                SO => {
                    // SO - Shift Out (alternate character set)
                    i += 1;
                }
                SI => {
                    // SI - Shift In (standard character set)
                    i += 1;
                }
                VT => {
                    // VT - Vertical tab
                    i += 1;
                }
                SOH | STX | ETX | EOT | ENQ | ACK | BEL | ETB | RS => {
                    // Other control characters - just skip
                    i += 1;
                }
                BS => {
                    // Backspace - remove last byte if present
                    if !self.current_line.is_empty() {
                        self.current_line.pop();
                    }
                    i += 1;
                }
                ESC => {
                    // Enter command sequence - block text accumulation
                    self.in_command_sequence = true;
                    i += 1;
                    if i >= data.len() {
                        i = start_pos;
                        break;
                    }
                    match self.handle_esc_command(&data, i) {
                        Ok(new_i) => {
                            if new_i == i || new_i <= start_pos {
                                // Handler didn't make progress - waiting for more data
                                i = start_pos;
                                // Keep in_command_sequence = true
                                break;
                            }
                            i = new_i;
                            // Command fully processed - allow text accumulation again
                            self.in_command_sequence = false;
                        }
                        Err(e) => return Err(e),
                    }
                }
                GS => {
                    // Enter command sequence - block text accumulation
                    self.in_command_sequence = true;
                    i += 1;
                    if i >= data.len() {
                        i = start_pos;
                        break;
                    }
                    match self.handle_gs_command(&data, i) {
                        Ok(new_i) => {
                            if new_i == i || new_i <= start_pos {
                                // Handler didn't make progress - waiting for more data
                                i = start_pos;
                                // Keep in_command_sequence = true
                                break;
                            }
                            i = new_i;
                            // Command fully processed - allow text accumulation again
                            self.in_command_sequence = false;
                        }
                        Err(e) => return Err(e),
                    }
                }
                FS => {
                    // Enter command sequence - block text accumulation
                    self.in_command_sequence = true;
                    i += 1;
                    if i >= data.len() {
                        i = start_pos;
                        break;
                    }
                    // FS command handling - many commands have unknown parameter counts
                    let cmd = data[i];
                    i += 1;
                    match cmd {
                        b'.' => {
                            // FS . n - Print NV bit image - 1 parameter
                            // Don't consume parameter if next byte is a command start
                            if i < data.len() {
                                let next = data[i];
                                // Only consume if not a command byte (ESC/GS/FS/DLE)
                                if next != ESC && next != GS && next != FS && next != DLE {
                                    i += 1;
                                }
                            }
                        }
                        b'p' => {
                            // FS p n m - Print NV bit image - 2 parameters
                            if i + 1 < data.len() {
                                i += 2;
                            }
                        }
                        b'q' => {
                            // FS q n [xL xH yL yH d1...dk] - Define NV bit image
                            if i < data.len() {
                                let n = data[i];
                                i += 1;
                                if n > 0 && i + 4 < data.len() {
                                    let xl = data[i] as usize;
                                    let xh = data[i + 1] as usize;
                                    let yl = data[i + 2] as usize;
                                    let yh = data[i + 3] as usize;
                                    let width = xl + (xh << 8);
                                    let height = yl + (yh << 8);
                                    let data_size = width.div_ceil(8) * height;
                                    i += 4 + data_size.min(data.len() - i);
                                }
                            }
                        }
                        b'(' => {
                            // FS ( fn pL pH [data...] - Extended commands with length
                            if i + 3 < data.len() {
                                let _fn = data[i]; // function code (e.g., 'A')
                                let p_l = data[i + 1] as usize;
                                let p_h = data[i + 2] as usize;
                                let len = p_l + (p_h << 8);
                                i += 3 + len.min(data.len() - i);
                            }
                        }
                        b'C' | b'g' | b'!' | b'&' | b'S' | b'-' => {
                            // Commands with 1 parameter
                            if i < data.len() {
                                i += 1;
                            }
                        }
                        _ => {
                            // Unknown FS subcommands - try to consume 1-2 likely parameter bytes
                            // Many proprietary commands use 1-2 bytes
                            if i < data.len() && (data[i] < 0x1B || data[i] > 0x7E) {
                                // Next byte doesn't look like a command start, consume it as parameter
                                i += 1;
                                // If it was high-bit, might be a 2-byte parameter
                                if i < data.len()
                                    && data[i - 1] > 0x7F
                                    && (data[i] < 0x1B || data[i] > 0x7E)
                                {
                                    i += 1;
                                }
                            }
                            if self.debug {
                                self.log_debug(&format!(
                                    "FS command 0x{:02X} - consumed {} parameter bytes",
                                    cmd,
                                    i - (start_pos + 2)
                                ));
                            }
                        }
                    }
                    // Command processed - allow text accumulation again
                    self.in_command_sequence = false;
                }
                LF => {
                    // LF: Print and line feed - flush current line and advance
                    self.in_command_sequence = false; // Exit command sequence, allow text again
                    self.last_was_binary = false; // LF marks start of text content
                    if !self.current_line.is_empty() {
                        self.flush_line();
                        self.current_line.clear();
                    } else if !self.elements.is_empty() {
                        // Only add separator for blank lines if we've already printed something
                        // This avoids extra spacing after init commands like ESC @
                        self.elements.push(ReceiptElement::Separator);
                    }
                    i += 1;
                }
                CR => {
                    // CR: Print and carriage return - flush current line
                    self.in_command_sequence = false; // Exit command sequence, allow text again
                    self.last_was_binary = false; // CR marks start of text content
                    if !self.current_line.is_empty() {
                        self.flush_line();
                        self.current_line.clear();
                    }
                    i += 1;
                }
                FF => {
                    self.current_line.clear();
                    // Only add FormFeed if the last element isn't already one
                    if !matches!(self.elements.last(), Some(ReceiptElement::FormFeed)) {
                        self.elements.push(ReceiptElement::FormFeed);
                    }
                    i += 1;
                }
                HT => {
                    // Only add tabs if not in command sequence
                    if !self.in_command_sequence {
                        // Add 4 spaces as tab
                        self.current_line.extend_from_slice(b"    ");
                    }
                    i += 1;
                }
                0x20..=0x7E | 0x80..=0xFF => {
                    // Printable characters (both ASCII and extended codepage)
                    if i == data.len() - 1 && !self.buffer.is_empty() {
                        break;
                    }
                    // Only accumulate text if we're NOT in a command sequence AND not after binary data
                    if !self.in_command_sequence && !self.last_was_binary {
                        if self.debug {
                            self.log_debug(&format!(
                                "Adding byte to line: 0x{:02X} at position {}",
                                byte, i
                            ));
                        }
                        self.current_line.push(byte);
                    }
                    i += 1;
                }
                0x00..=0x1F | 0x7F => {
                    // Control characters (including DEL)
                    // Silently consume these - they're control codes, not printable text
                    i += 1;
                }
            }
        }

        self.buffer.drain(0..i);

        // Don't auto-flush at buffer end - only flush on explicit line terminators (LF, CR)
        // This prevents fragmenting text that arrives in multiple TCP packets

        Ok(())
    }

    fn flush_line(&mut self) {
        if self.current_line.is_empty() {
            return;
        }

        if self.debug {
            self.log_debug(&format!(
                "Flushing line: {} bytes, codepage={}",
                self.current_line.len(),
                self.state.code_page
            ));
        }

        // Decode bytes using current codepage
        let decoded = if self.state.code_page == 0 {
            // CP437 - use codepage-437 crate
            String::borrow_from_cp437(&self.current_line, &CP437_CONTROL)
        } else {
            // Other codepages - use encoding_rs
            let (decoded_cow, _encoding_used, had_errors) =
                self.state.encoding.decode(&self.current_line);

            if self.debug {
                if had_errors {
                    self.log_debug(&format!(
                        "Decoding errors in line, codepage={}",
                        self.state.code_page
                    ));
                }
                self.log_debug(&format!("Decoded: {:?}", decoded_cow));
            }

            decoded_cow.into_owned()
        };

        self.elements.push(ReceiptElement::Text {
            content: decoded,
            bold: self.state.bold,
            underline: self.state.underline,
            double_width: self.state.double_width,
            double_height: self.state.double_height,
            inverted: self.state.inverted,
            alignment: self.state.alignment.clone(),
            density: self.state.print_density,
            offset: self.state.horizontal_offset,
            left_margin: self.state.left_margin,
            character_spacing: self.state.character_spacing,
            double_strike: self.state.double_strike,
            font: self.state.font,
            print_area_width: self.state.print_area_width,
        });

        // Reset horizontal offset after use (ESC $ is one-time positioning)
        self.state.horizontal_offset = 0;
    }

    fn handle_esc_command(&mut self, data: &[u8], mut i: usize) -> Result<usize> {
        let cmd = data[i];
        match cmd {
            b'@' => {
                self.state = PrinterState::default();
                i += 1;
            }
            b'E' => {
                i += 1;
                if i < data.len() {
                    self.state.bold = data[i] == 1;
                    i += 1;
                }
            }
            b'-' => {
                i += 1;
                if i < data.len() {
                    let n = data[i];
                    // n = 0: off, n = 1 or 2: on (with thickness)
                    // Only consider actual values 1-2, not ASCII '1' '2'
                    self.state.underline = n == 1 || n == 2;
                    i += 1;
                }
            }
            b'a' => {
                i += 1;
                if i < data.len() {
                    self.state.alignment = match data[i] {
                        0 => Alignment::Left,
                        1 => Alignment::Center,
                        2 => Alignment::Right,
                        _ => Alignment::Left,
                    };
                    i += 1;
                }
            }
            b'!' => {
                i += 1;
                if i < data.len() {
                    let mode = data[i];
                    self.state.bold = (mode & 0x08) != 0;
                    self.state.double_height = (mode & 0x10) != 0;
                    self.state.double_width = (mode & 0x20) != 0;
                    self.state.underline = (mode & 0x80) != 0;
                    i += 1;
                }
            }
            b'd' => {
                i += 1;
                if i < data.len() {
                    let lines = data[i];
                    for _ in 0..lines {
                        self.elements.push(ReceiptElement::Separator);
                    }
                    i += 1;
                }
            }
            b'*' => {
                i += 1;
                i = self.handle_raster_graphics(data, i)?;
            }
            b'~' => {
                i += 1;
                if i < data.len() {
                    self.state.print_density = data[i].min(8);
                    i += 1;
                }
            }
            b'p' => {
                i += 1;
                if i + 2 < data.len() {
                    let pin = data[i];
                    let on_time = data[i + 1];
                    let off_time = data[i + 2];
                    self.elements.push(ReceiptElement::CashDrawer {
                        pin,
                        on_time,
                        off_time,
                    });
                    i += 3;
                }
            }
            b' ' => {
                // ESC SP n - Set right-side character spacing
                i += 1;
                if i < data.len() {
                    self.state.character_spacing = data[i];
                    self.log_debug(&format!("ESC SP: character spacing = {}", data[i]));
                    i += 1;
                }
            }
            b'$' => {
                // ESC $ - Set absolute horizontal print position
                i += 1;
                if i + 1 < data.len() {
                    let nl = data[i] as u16;
                    let nh = data[i + 1] as u16;
                    self.state.horizontal_offset = nl + (nh << 8);
                    self.log_debug(&format!(
                        "ESC $: set horizontal offset to {}",
                        self.state.horizontal_offset
                    ));
                    i += 2;
                }
            }
            b'\\' => {
                // ESC \ - Set relative horizontal print position
                i += 1;
                if i + 1 < data.len() {
                    let nl = data[i] as i16;
                    let nh = data[i + 1] as i16;
                    let relative_offset = nl + (nh << 8);
                    // Add to current horizontal offset (can be negative)
                    self.state.horizontal_offset =
                        ((self.state.horizontal_offset as i16) + relative_offset).max(0) as u16;
                    self.log_debug(&format!(
                        "ESC \\: relative offset {} -> total {}",
                        relative_offset, self.state.horizontal_offset
                    ));
                    i += 2;
                }
            }
            b'K' | b'L' | b'Y' | b'Z' => {
                // ESC K/L/Y/Z - Select bit image mode
                i += 1;
                if i + 1 < data.len() {
                    let nl = data[i] as usize;
                    let nh = data[i + 1] as usize;
                    let width = nl + (nh << 8);
                    i += 2;
                    // Skip image data
                    let bytes_needed = match cmd {
                        b'K' | b'L' => width,
                        b'Y' | b'Z' => width * 2,
                        _ => width,
                    };
                    if i + bytes_needed <= data.len() {
                        i += bytes_needed;
                    }
                }
            }
            b'D' => {
                // ESC D - Set horizontal tab positions
                i += 1;
                // Read tab positions until NUL
                while i < data.len() && data[i] != 0 {
                    i += 1;
                }
                if i < data.len() {
                    i += 1; // skip NUL
                }
            }
            b'S' | b'T' | b'U' | b'W' => {
                // ESC S/T - Standard/page mode selection
                // ESC U - Unidirectional printing
                // ESC W - Set print area in page mode
                i += 1;
                if i < data.len() {
                    if cmd == b'W' && i + 7 < data.len() {
                        // W takes 8 parameters
                        i += 8;
                    } else {
                        i += 1;
                    }
                }
            }
            b'c' => {
                // ESC c - Paper sensor commands
                i += 1;
                if i + 1 < data.len() {
                    i += 2;
                }
            }
            b'i' => {
                // ESC i - Partial cut (obsolete)
                i += 1;
            }
            b's' => {
                // ESC s - Select paper sensor(s)
                i += 1;
                if i < data.len() {
                    i += 1;
                }
            }
            0x06 => {
                // ESC ACK n - Enable/disable panel buttons (or ASB in some implementations)
                i += 1;
                if i < data.len() {
                    let _n = data[i];
                    self.log_debug(&format!(
                        "ESC ACK: n=0x{:02X} (acknowledged, not implemented)",
                        _n
                    ));
                    i += 1;
                }
            }
            b'u' => {
                // ESC u - Transmit peripheral device status (obsolete)
                i += 1;
                if i < data.len() {
                    i += 1;
                }
            }
            b'v' => {
                // ESC v - Transmit paper sensor status (obsolete)
                i += 1;
                if i < data.len() {
                    i += 1;
                }
            }
            b't' => {
                // ESC t - Select character code table (ESC/POS standard)
                i += 1;
                if i < data.len() {
                    self.state.code_page = data[i];
                    // Map codepage numbers to encoding_rs encodings
                    // Note: CP437 (codepage 0) is handled specially in flush_line()
                    self.state.encoding = match data[i] {
                        0 => encoding_rs::WINDOWS_1252,  // CP437 (handled specially)
                        1 => encoding_rs::WINDOWS_1252,  // Katakana (approximation)
                        2 => encoding_rs::WINDOWS_1252,  // CP850
                        3 => encoding_rs::WINDOWS_1252,  // CP860
                        4 => encoding_rs::WINDOWS_1252,  // CP863
                        5 => encoding_rs::WINDOWS_1252,  // CP865
                        16 => encoding_rs::WINDOWS_1252, // Windows-1252 (Western European)
                        17 => encoding_rs::WINDOWS_1251, // CP866 -> Windows-1251 (Cyrillic)
                        18 => encoding_rs::WINDOWS_1250, // CP852 -> Windows-1250 (Central European)
                        19 => encoding_rs::WINDOWS_1252, // CP858 (like CP850 with Euro)
                        20 => encoding_rs::SHIFT_JIS,    // Shift JIS (Japanese)
                        21 => encoding_rs::SHIFT_JIS,
                        255 => encoding_rs::SHIFT_JIS,
                        _ => encoding_rs::WINDOWS_1252, // Default fallback
                    };
                    if self.debug {
                        self.log_debug(&format!("ESC t: selected codepage {}", data[i]));
                    }
                    i += 1;
                }
            }
            b'M' => {
                // ESC M n - Select character font
                // n=0: Font A, n=1: Font B, n=2: Font C (if supported)
                i += 1;
                if i < data.len() {
                    self.state.font = data[i];
                    self.log_debug(&format!("ESC M: font = {}", data[i]));
                    i += 1;
                }
            }
            b'R' | b'r' | b'%' => {
                // Character set, region, user-defined char mode
                i += 1;
                if i < data.len() {
                    i += 1;
                }
            }
            b'2' => {
                // ESC 2 - Set default line spacing (1/6 inch = ~30 dots at 203 DPI)
                self.state.line_spacing = 30;
                self.log_debug("ESC 2: reset to default line spacing (30 dots)");
                i += 1;
            }
            b'3' => {
                // ESC 3 n - Set line spacing to n dots
                i += 1;
                if i < data.len() {
                    self.state.line_spacing = data[i];
                    self.log_debug(&format!("ESC 3: line spacing = {} dots", data[i]));
                    i += 1;
                }
            }
            b'{' => {
                // Upside down mode
                i += 1;
                if i < data.len() {
                    i += 1;
                }
            }
            b'G' => {
                // ESC G n - Double-strike mode (makes text darker/bolder)
                i += 1;
                if i < data.len() {
                    self.state.double_strike = data[i] != 0;
                    self.log_debug(&format!(
                        "ESC G: double-strike = {}",
                        self.state.double_strike
                    ));
                    i += 1;
                }
            }
            b'J' => {
                // ESC J n - Print and feed n lines (used by zj-58 CUPS driver)
                i += 1;
                if i < data.len() {
                    let lines = data[i];
                    self.log_debug(&format!("ESC J: feed {} lines", lines));
                    // Add line feeds as specified (each line is ~1/6 inch or ~4.23mm)
                    // Display exactly as ESC/POS specifies for accurate virtual printer behavior
                    for _ in 0..lines {
                        self.elements.push(ReceiptElement::Separator);
                    }
                    i += 1;
                }
            }
            b'V' => {
                // 90-degree rotation
                i += 1;
                if i < data.len() {
                    i += 1;
                }
            }
            b'(' => {
                // ESC ( - Extended commands
                i += 1;
                if i + 2 < data.len() {
                    let p_l = data[i + 1] as usize;
                    let p_h = data[i + 2] as usize;
                    let len = p_l + (p_h << 8);
                    i += 3 + len;
                }
            }
            b'&' => {
                // ESC & - Define user-defined characters
                i += 1;
                if i + 2 < data.len() {
                    let y = data[i] as usize;
                    let c1 = data[i + 1] as usize;
                    let c2 = data[i + 2] as usize;
                    i += 3;
                    let num_chars = if c2 >= c1 { c2 - c1 + 1 } else { 0 };
                    let bytes_per_char = y * 12_usize.div_ceil(8);
                    i += num_chars * bytes_per_char;
                }
            }
            b'?' => {
                // ESC ? - Cancel user-defined characters
                i += 1;
                if i < data.len() {
                    i += 1;
                }
            }
            b'=' => {
                // ESC = - Select peripheral device
                i += 1;
                if i < data.len() {
                    i += 1;
                }
            }
            b'<' => {
                // ESC < - Return home
                i += 1;
            }
            _ => {
                // Unknown ESC command - assume it has at least 1 parameter
                if self.debug {
                    self.log_debug(&format!("Unknown ESC command: 0x{:02X}", cmd));
                }
                i += 1;
                // Try to consume 1 parameter byte to prevent leakage
                if i < data.len() {
                    i += 1;
                }
            }
        }
        Ok(i)
    }

    fn handle_gs_command(&mut self, data: &[u8], mut i: usize) -> Result<usize> {
        let cmd = data[i];
        match cmd {
            b'8' => {
                // GS 8 - Extended command (L = raster graphics)
                let start_i = i - 1;
                i += 1;
                if i < data.len() {
                    if data[i] == b'L' {
                        i = self.handle_gs_8l(data, i)?;
                    } else {
                        // Other GS 8 subcommands (structure: GS 8 fn p1 p2 p3 p4 data...)
                        let subcmd = data[i];
                        i += 1; // skip subcommand

                        // Read length bytes
                        if i + 4 > data.len() {
                            // Not enough data for length - wait for more
                            if self.debug {
                                self.log_debug(&format!(
                                    "GS 8 0x{:02X}: waiting for length bytes",
                                    subcmd
                                ));
                            }
                            return Ok(start_i);
                        }

                        let p1 = data[i] as usize;
                        let p2 = data[i + 1] as usize;
                        let p3 = data[i + 2] as usize;
                        let p4 = data[i + 3] as usize;
                        let len = p1 | (p2 << 8) | (p3 << 16) | (p4 << 24);
                        i += 4;

                        // Check if we have all the data
                        let skip = len.min(1_000_000);
                        if i + skip > data.len() {
                            // Not enough data - wait for more
                            if self.debug {
                                self.log_debug(&format!(
                                    "GS 8 0x{:02X}: waiting for {} data bytes (have {})",
                                    subcmd,
                                    skip,
                                    data.len() - i
                                ));
                            }
                            return Ok(start_i);
                        }

                        // Skip all the data
                        i += skip;
                    }
                }
            }
            b'V' => {
                i += 1;
                if i < data.len() {
                    i = self.handle_paper_cut(data, i)?;
                }
            }
            b'v' => {
                i += 1;
                if i < data.len() {
                    i = self.handle_raster_graphics_gs(data, i)?;
                }
            }
            b'!' => {
                // GS ! - Select character size (width and height multipliers)
                // Bits 0-2: width (0-7), Bits 4-6: height (0-7)
                i += 1;
                if i < data.len() {
                    let mode = data[i];
                    let width_mul = (mode & 0x07) + 1;
                    let height_mul = ((mode >> 4) & 0x07) + 1;
                    self.state.double_width = width_mul > 1;
                    self.state.double_height = height_mul > 1;
                    i += 1;
                }
            }
            b'B' => {
                i += 1;
                if i < data.len() {
                    self.state.inverted = data[i] == 1;
                    i += 1;
                }
            }
            b'L' => {
                // GS L nL nH - Set left margin (in dots)
                i += 1;
                if i + 1 < data.len() {
                    let nl = data[i] as u16;
                    let nh = data[i + 1] as u16;
                    self.state.left_margin = nl + (nh << 8);
                    self.log_debug(&format!(
                        "GS L: left margin = {} dots",
                        self.state.left_margin
                    ));
                    i += 2;
                }
            }
            b'W' => {
                // GS W nL nH - Set print area width (in dots)
                i += 1;
                if i + 1 < data.len() {
                    let nl = data[i] as u16;
                    let nh = data[i + 1] as u16;
                    self.state.print_area_width = nl + (nh << 8);
                    self.log_debug(&format!(
                        "GS W: print area width = {} dots",
                        self.state.print_area_width
                    ));
                    i += 2;
                }
            }
            b'H' | b'h' | b'w' | b'k' => {
                // Barcode height, HRI position, barcode width, barcode print
                i += 1;
                if i < data.len() {
                    if cmd == b'k' {
                        // Barcode data follows
                        let barcode_type = data[i];
                        i += 1;
                        if barcode_type < 6 {
                            // Variable length barcode - find NUL terminator
                            while i < data.len() && data[i] != 0 {
                                i += 1;
                            }
                            if i < data.len() {
                                i += 1; // skip NUL
                            }
                        } else {
                            // Fixed length barcode
                            if i < data.len() {
                                let len = data[i] as usize;
                                i += 1 + len;
                            }
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'(' => {
                // Extended commands
                i += 1;
                if i < data.len() {
                    let subcmd = data[i];
                    if subcmd == b'k' {
                        // QR Code commands
                        i = self.handle_qr_code(data, i)?;
                    } else {
                        // Other extended commands
                        if i + 2 < data.len() {
                            let p_l = data[i + 1] as usize;
                            let p_h = data[i + 2] as usize;
                            let len = p_l + (p_h << 8);
                            i += 3 + len;
                        }
                    }
                }
            }
            b'a' => {
                // GS a n - Enable/disable Automatic Status Back (ASB)
                // n bits specify which status types to report automatically
                i += 1;
                if i < data.len() {
                    let asb_flags = data[i];
                    self.log_debug(&format!("GS a: ASB flags=0x{:02X}", asb_flags));

                    // If ASB is enabled (n != 0), send 4-byte ASB status immediately
                    if asb_flags != 0 {
                        // ASB format (4 bytes):
                        // Byte 0: 0x10 = binary 00010000
                        //   Bit 0,1 = 0 (fixed)
                        //   Bit 2 = 0 (drawer pin LOW)
                        //   Bit 3 = 0 (online)
                        //   Bit 4 = 1 (fixed)
                        //   Bit 5 = 0 (cover closed)
                        //   Bit 6 = 0 (not feeding paper)
                        //   Bit 7 = 0 (fixed)
                        // Byte 1: 0x00 = all OK (no errors, not waiting)
                        // Byte 2: 0x00 = paper sensors OK (paper present)
                        // Byte 3: 0x00 = reserved
                        self.response_queue.push(0x10);
                        self.response_queue.push(0x00);
                        self.response_queue.push(0x00);
                        self.response_queue.push(0x00);
                        self.log_debug("GS a: queued 4-byte ASB status (online, no errors)");
                    }
                    i += 1;
                }
            }
            b'I' => {
                // GS I n - Transmit printer ID information
                // Response format: 0x5f + "string" + 0x00 (block data format)
                i += 1;
                if i < data.len() {
                    let n = data[i];
                    self.log_debug(&format!("GS I: query type=0x{:02X}", n));

                    // Queue response based on query type (block data format)
                    match n {
                        0x42 => {
                            // Manufacturer name (0x42 = 66)
                            // Send in block data format: 0x5f + "CITIZEN" + 0x00
                            // (use CITIZEN not EPSON so receiptio switches to 'escpos' mode)
                            self.response_queue.push(0x5f); // Block data start
                            self.response_queue.extend_from_slice(b"CITIZEN");
                            self.response_queue.push(0x00); // Null terminator
                            self.log_debug("GS I 0x42: sent manufacturer 'CITIZEN' (block data)");
                        }
                        0x43 => {
                            // Model name (0x43 = 67)
                            // Send in block data format: 0x5f + "CT-S310" + 0x00
                            self.response_queue.push(0x5f); // Block data start
                            self.response_queue.extend_from_slice(b"CT-S310");
                            self.response_queue.push(0x00); // Null terminator
                            self.log_debug("GS I 0x43: sent model 'CT-S310' (block data)");
                        }
                        _ => {
                            self.log_debug(&format!("GS I: unknown query type 0x{:02X}", n));
                        }
                    }
                    i += 1;
                }
            }
            b'r' => {
                // GS r n - Transmit status
                i += 1;
                if i < data.len() {
                    let _n = data[i];
                    self.log_debug(&format!("GS r: transmit status n=0x{:02X}", _n));

                    // Send 1-byte status response
                    // Status byte format: bit pattern must have (value & 0x90) === 0
                    // 0x08 = 00001000 (online, paper present, no errors)
                    //   Bit 3 = 1: paper present
                    //   Bit 4 = 0: online (not offline)
                    //   Bit 7 = 0: (required by receiptio)
                    self.response_queue.push(0x08);
                    self.log_debug("GS r: queued status response 0x08 (online, paper OK)");
                    i += 1;
                }
            }
            b'$' => {
                // GS $ nL nH - Set absolute vertical print position
                // Used by receiptio for positioning each line
                i += 1;
                if i + 1 < data.len() {
                    let nl = data[i] as u16;
                    let nh = data[i + 1] as u16;
                    let vertical_pos = nl + (nh << 8);
                    self.log_debug(&format!("GS $: set vertical position to {}", vertical_pos));
                    // VirtualESC renders sequentially, so we acknowledge but don't use this
                    i += 2;
                }
            }
            0x00 | 0x80 | 0xF7 => {
                // Additional GS commands found in real data
                i += 1;
                // Consume likely parameter
                if i < data.len() {
                    i += 1;
                }
            }
            _ => {
                // Unknown GS command - assume it has at least 1 parameter
                if self.debug {
                    self.log_debug(&format!("Unknown GS command: 0x{:02X}", cmd));
                }
                i += 1;
                // Try to consume 1 parameter byte to prevent leakage
                if i < data.len() {
                    i += 1;
                }
            }
        }
        Ok(i)
    }

    fn handle_raster_graphics(&mut self, data: &[u8], i: usize) -> Result<usize> {
        let start_i = i - 2; // Point to ESC byte, not '*' byte (i-1=*, i-2=ESC)

        if i + 3 > data.len() {
            self.log_debug("ESC * incomplete: not enough header bytes");
            return Ok(start_i);
        }

        let m = data[i];
        let nl = data[i + 1] as usize;
        let nh = data[i + 2] as usize;
        let width = nl + (nh << 8);
        let height = match m {
            0 | 1 => 8,
            32 | 33 => 24,
            _ => 8,
        };

        let mut pos = i + 3;

        // Validate dimensions
        if width == 0 || width > 10000 {
            self.log_debug(&format!("ESC * invalid width: {}", width));
            return Ok(pos);
        }

        // ESC * uses COLUMN-based format, not raster!
        // Each column is height/8 bytes (8-dot) or height/8*3 bytes (24-dot)
        let bytes_per_column = height / 8;
        let total_bytes = width * bytes_per_column;

        self.log_debug(&format!(
            "ESC * column-based: m={}, width={}, height={}, bytes_per_col={}, need {} bytes",
            m, width, height, bytes_per_column, total_bytes
        ));

        if total_bytes > 1_000_000 {
            self.log_debug("ESC * dimensions too large, skipping");
            return Ok(pos);
        }

        if pos + total_bytes > data.len() {
            self.log_debug(&format!(
                "ESC * incomplete: have {}, need {}",
                data.len() - pos,
                total_bytes
            ));
            return Ok(start_i);
        }

        // Additional safety check before slicing
        if pos >= data.len() || pos + total_bytes > data.len() {
            self.log_debug("ESC * bounds check failed");
            return Ok(start_i);
        }

        // Flush any pending text before image
        if !self.current_line.is_empty() {
            self.flush_line();
            self.current_line.clear();
        }

        // Convert column-based data to row-based raster data for rendering
        let column_data = &data[pos..pos + total_bytes];
        let raster_data = self.column_to_raster(column_data, width, height);

        self.elements.push(ReceiptElement::RasterImage {
            width,
            height,
            data: raster_data,
            offset: self.state.horizontal_offset,
            density: self.state.print_density,
            alignment: self.state.alignment.clone(),
            bytes_per_line: width.div_ceil(8), // Calculate from pixel width
            print_area_width: self.state.print_area_width,
        });

        // Reset offset after rendering
        self.state.horizontal_offset = 0;

        // Mark that we just processed binary data - don't treat following ASCII bytes as text
        self.last_was_binary = true;

        pos += total_bytes;

        Ok(pos)
    }

    fn column_to_raster(&self, column_data: &[u8], width: usize, height: usize) -> Vec<u8> {
        let bytes_per_column = height / 8;
        let bytes_per_row = width.div_ceil(8);
        let mut raster_data = vec![0u8; bytes_per_row * height];

        // Convert column format to raster format
        // Column format: each byte represents 8 vertical pixels in a column
        // Raster format: each byte represents 8 horizontal pixels in a row

        for col in 0..width {
            let column_offset = col * bytes_per_column;

            for byte_in_col in 0..bytes_per_column {
                if column_offset + byte_in_col >= column_data.len() {
                    break;
                }

                let col_byte = column_data[column_offset + byte_in_col];

                // Each bit in this byte represents a pixel at a different row
                for bit in 0..8 {
                    let y = byte_in_col * 8 + bit;
                    if y >= height {
                        break;
                    }

                    // Extract the pixel value (1 = black, 0 = white)
                    let pixel = (col_byte >> (7 - bit)) & 1;

                    // Set the corresponding bit in the raster data
                    let row_byte_idx = y * bytes_per_row + (col / 8);
                    let row_bit_idx = 7 - (col % 8);

                    if row_byte_idx < raster_data.len() {
                        raster_data[row_byte_idx] |= pixel << row_bit_idx;
                    }
                }
            }
        }

        raster_data
    }

    fn handle_raster_graphics_gs(&mut self, data: &[u8], i: usize) -> Result<usize> {
        let start_i = i - 2; // Point to GS byte, not 'v' byte (i-1=v, i-2=GS)

        self.log_debug(&format!("GS v: entered handler at position {}", i));

        if i + 6 > data.len() {
            self.log_debug(&format!(
                "GS v incomplete: not enough header bytes (have {}, need {})",
                data.len() - i,
                6
            ));
            return Ok(start_i);
        }

        // zj-58 format: GS v variant m xL xH yL yH [data]
        // escRasterMode[] = "\x1dv0\0" sends: GS v '0' 0x00
        // Then mputnum(width) and mputnum(height) send little-endian 2-byte values
        let variant = data[i]; // '0' = 0x30
        let _m = data[i + 1]; // 0x00 (mode)
        let xl = data[i + 2] as usize;
        let xh = data[i + 3] as usize;
        let yl = data[i + 4] as usize;
        let yh = data[i + 5] as usize;

        self.log_debug(&format!(
            "GS v: raw bytes at i: [{:02X} {:02X} {:02X} {:02X} {:02X} {:02X}]",
            data[i],
            data[i + 1],
            data[i + 2],
            data[i + 3],
            data[i + 4],
            data[i + 5]
        ));
        self.log_debug(&format!(
            "GS v: variant=0x{:02X} m=0x{:02X}, xl=0x{:02X} xh=0x{:02X} yl=0x{:02X} yh=0x{:02X}",
            variant, _m, xl, xh, yl, yh
        ));

        let mut pos = i + 6;

        // GS v 0: xL/xH are width in BYTES, yL/yH are height in DOTS (pixels)
        let width_in_bytes = xl + (xh << 8);
        let height = yl + (yh << 8);
        let width = width_in_bytes * 8; // Convert bytes to pixels for rendering

        // Validate dimensions
        if width_in_bytes == 0 || height == 0 {
            self.log_debug(&format!(
                "GS v invalid dimensions: {} bytes x {} pixels",
                width_in_bytes, height
            ));
            return Ok(pos);
        }

        if width > 10000 || height > 10000 {
            self.log_debug(&format!(
                "GS v dimensions too large: {}x{} pixels, attempting to skip raster data",
                width, height
            ));
            // Still need to skip the raster data even if dimensions seem wrong
            // Otherwise the raster bytes will be processed as text
            let total_bytes = width_in_bytes * height;
            if total_bytes > 5_000_000 {
                self.log_debug("GS v: calculated bytes too large, cannot skip safely");
                return Ok(start_i); // Wait for correct data or give up
            }
            if pos + total_bytes > data.len() {
                self.log_debug(&format!(
                    "GS v: not enough data to skip (need {} more bytes)",
                    total_bytes - (data.len() - pos)
                ));
                return Ok(start_i); // Wait for more data
            }
            return Ok(pos + total_bytes); // Skip past the raster data
        }

        let total_bytes = width_in_bytes * height;

        self.log_debug(&format!(
            "GS v raster: width={} pixels ({} bytes), height={} pixels, need {} bytes",
            width, width_in_bytes, height, total_bytes
        ));

        if total_bytes > 5_000_000 {
            self.log_debug("GS v raster: calculated bytes too large, skipping");
            return Ok(pos);
        }

        if pos + total_bytes > data.len() {
            self.log_debug(&format!(
                "GS v incomplete: have {}, need {}",
                data.len() - pos,
                total_bytes
            ));
            return Ok(start_i);
        }

        // Additional safety check before slicing
        if pos >= data.len() || pos + total_bytes > data.len() {
            self.log_debug("GS v bounds check failed");
            return Ok(start_i);
        }

        // Flush any pending text before image (already cleared by caller)
        if !self.current_line.is_empty() {
            self.flush_line();
            self.current_line.clear();
        }

        // Debug: dump first 64 bytes of raster data to see the pattern
        if self.debug {
            let preview_len = std::cmp::min(64, total_bytes);
            let mut hex_str = String::new();
            for i in 0..preview_len {
                hex_str.push_str(&format!("{:02X} ", data[pos + i]));
                if (i + 1) % 16 == 0 {
                    hex_str.push('\n');
                }
            }
            self.log_debug(&format!(
                "GS v raster data (first {} bytes):\n{}",
                preview_len, hex_str
            ));

            // Also show bytes per line calculation
            self.log_debug(&format!(
                "Width={} pixels -> {} bytes per line, {} total lines",
                width, width_in_bytes, height
            ));

            // Save raster data to a PBM file for inspection
            use std::io::Write;
            let filename = format!("raster_{}x{}.pbm", width, height);
            if let Ok(mut file) = std::fs::File::create(&filename) {
                // PBM format: P4 (binary)
                writeln!(file, "P4").ok();
                writeln!(file, "{} {}", width, height).ok();
                file.write_all(&data[pos..pos + total_bytes]).ok();
                self.log_debug(&format!("Saved raster to {}", filename));
            }
        }

        // GS v data is in standard raster format (row-based), NOT column format
        // Just use the data directly
        self.elements.push(ReceiptElement::RasterImage {
            width,
            height,
            data: data[pos..pos + total_bytes].to_vec(),
            offset: self.state.horizontal_offset,
            density: self.state.print_density,
            alignment: self.state.alignment.clone(),
            bytes_per_line: width_in_bytes, // Use actual bytes from command
            print_area_width: self.state.print_area_width,
        });

        // Reset offset after rendering
        self.state.horizontal_offset = 0;

        // Mark that we just processed binary data - don't treat following ASCII bytes as text
        self.last_was_binary = true;

        pos += total_bytes;

        Ok(pos)
    }

    fn handle_gs_8l(&mut self, data: &[u8], mut i: usize) -> Result<usize> {
        let start_i = i - 1;

        // GS 8 L p1 p2 p3 p4 m fn a bx by c xL xH yL yH d1...dk
        if i + 10 > data.len() {
            self.log_debug("GS 8 L incomplete: not enough header bytes");
            return Ok(start_i);
        }

        i += 1; // skip 'L'

        let p1 = data[i] as u32;
        let p2 = data[i + 1] as u32;
        let p3 = data[i + 2] as u32;
        let p4 = data[i + 3] as u32;
        let data_len = p1 | (p2 << 8) | (p3 << 16) | (p4 << 24);

        let m = data[i + 4];
        let _fn = data[i + 5];
        let _a = data[i + 6];
        let _bx = data[i + 7];
        let _by = data[i + 8];
        let _c = data[i + 9];

        i += 10;

        if m == 48 || m == 112 {
            if i + 4 > data.len() {
                self.log_debug("GS 8 L incomplete: not enough dimension bytes");
                return Ok(start_i);
            }

            let xl = data[i] as usize;
            let xh = data[i + 1] as usize;
            let yl = data[i + 2] as usize;
            let yh = data[i + 3] as usize;

            let width = xl | (xh << 8);
            let height = yl | (yh << 8);

            i += 4;

            let image_bytes = width.div_ceil(8) * height;

            self.log_debug(&format!(
                "GS 8 L raster: m={}, width={}, height={}, need {} bytes",
                m, width, height, image_bytes
            ));

            if data_len as usize > 100_000 || image_bytes > 5_000_000 {
                self.log_debug("GS 8 L: dimensions too large, skipping");
                // data_len includes m,fn,a,bx,by,c (6 bytes) which we already consumed
                // We need to skip the remaining data_len - 6 bytes
                let skip = (data_len as usize).saturating_sub(6);
                if i + skip <= data.len() {
                    return Ok(i + skip);
                } else {
                    // Not enough data to skip - wait for more
                    return Ok(start_i);
                }
            }

            if i + image_bytes > data.len() {
                self.log_debug(&format!(
                    "GS 8 L incomplete: have {}, need {}",
                    data.len() - i,
                    image_bytes
                ));
                return Ok(start_i);
            }

            if !self.current_line.is_empty() {
                self.flush_line();
                self.current_line.clear();
            }

            self.elements.push(ReceiptElement::RasterImage {
                width,
                height,
                data: data[i..i + image_bytes].to_vec(),
                offset: self.state.horizontal_offset,
                density: self.state.print_density,
                alignment: self.state.alignment.clone(),
                bytes_per_line: width.div_ceil(8), // Calculate from pixel width
                print_area_width: self.state.print_area_width,
            });

            // Reset offset after rendering
            self.state.horizontal_offset = 0;

            // Mark that we just processed binary data
            self.last_was_binary = true;

            i += image_bytes;
        } else {
            let skip = (data_len as usize).saturating_sub(6);
            i += skip.min(data.len() - i);
        }

        Ok(i)
    }

    fn handle_qr_code(&mut self, data: &[u8], mut i: usize) -> Result<usize> {
        let start_i = i - 1;

        // GS ( k pL pH cn fn [parameters]
        if i + 4 > data.len() {
            self.log_debug("GS ( k incomplete: not enough header bytes");
            return Ok(start_i);
        }

        i += 1; // skip 'k'

        let p_l = data[i] as usize;
        let p_h = data[i + 1] as usize;
        let param_len = p_l | (p_h << 8);

        let cn = data[i + 2];
        let fn_code = data[i + 3];

        i += 4;

        if cn != 49 {
            // Not a QR code command
            let skip = param_len.saturating_sub(2);
            i += skip.min(data.len() - i);
            return Ok(i);
        }

        match fn_code {
            65 | 67 => {
                // 65: Set QR model, 67: Set module size
                if i < data.len() {
                    if fn_code == 67 {
                        self.qr_size = data[i];
                    }
                    i += 1;
                }
            }
            69 => {
                // Set error correction level
                if i < data.len() {
                    self.qr_error_correction = data[i];
                    i += 1;
                }
            }
            80 => {
                // Store QR data
                let data_len = param_len.saturating_sub(3);
                if i + data_len > data.len() {
                    self.log_debug("GS ( k QR data incomplete");
                    return Ok(start_i);
                }
                self.qr_data = data[i..i + data_len].to_vec();
                i += data_len;
            }
            81 => {
                // Print QR code
                if !self.qr_data.is_empty() {
                    if !self.current_line.is_empty() {
                        self.flush_line();
                        self.current_line.clear();
                    }

                    let qr_string = String::from_utf8_lossy(&self.qr_data).to_string();
                    let size = (self.qr_size as usize).clamp(1, 16);

                    self.elements.push(ReceiptElement::QrCode {
                        data: qr_string,
                        size,
                        alignment: self.state.alignment.clone(),
                        offset: self.state.horizontal_offset,
                        print_area_width: self.state.print_area_width,
                    });

                    // Reset horizontal offset after use
                    self.state.horizontal_offset = 0;

                    self.qr_data.clear();
                }
            }
            _ => {
                // Unknown QR function
                let skip = param_len.saturating_sub(2);
                i += skip.min(data.len() - i);
            }
        }

        Ok(i)
    }

    fn handle_paper_cut(&mut self, data: &[u8], mut i: usize) -> Result<usize> {
        let mode = data[i];
        i += 1;

        let cut_type = match mode {
            0 | 48 => "FULL CUT",
            1 | 49 => "PARTIAL CUT",
            65 => "FEED & FULL CUT",
            66 => "FEED & PARTIAL CUT",
            _ => "UNKNOWN CUT",
        };

        self.flush_line();
        self.elements.push(ReceiptElement::PaperCut {
            cut_type: cut_type.to_string(),
        });

        Ok(i)
    }
}

#[derive(Clone)]
struct AppState {
    elements: Arc<Mutex<Vec<ReceiptElement>>>,
    connections: Arc<Mutex<Vec<String>>>,
    paper_size: Arc<Mutex<PaperSize>>,
    repaint_ctx: Arc<Mutex<Option<egui::Context>>>,
    /// When the most recent element landed. A receipt arrives over several TCP
    /// reads, so a non-empty `elements` only means one has *started*; this is how
    /// a caller tells "still streaming" from "finished".
    last_element_at: Arc<Mutex<Option<std::time::Instant>>>,
}

impl AppState {
    fn new() -> Self {
        Self {
            elements: Arc::new(Mutex::new(Vec::new())),
            connections: Arc::new(Mutex::new(Vec::new())),
            paper_size: Arc::new(Mutex::new(PaperSize::Size80mm)),
            repaint_ctx: Arc::new(Mutex::new(None)),
            last_element_at: Arc::new(Mutex::new(None)),
        }
    }

    fn set_repaint_context(&self, ctx: &egui::Context) {
        *self.repaint_ctx.lock().unwrap() = Some(ctx.clone());
    }

    fn request_repaint(&self) {
        if let Some(ctx) = self.repaint_ctx.lock().unwrap().as_ref() {
            ctx.request_repaint();
        }
    }

    /// Called by the socket thread each time new elements are appended.
    fn note_element_arrival(&self) {
        *self.last_element_at.lock().unwrap() = Some(std::time::Instant::now());
    }

    /// Drop the receipt and forget when it last grew.
    fn clear_receipt(&self) {
        self.elements.lock().unwrap().clear();
        *self.last_element_at.lock().unwrap() = None;
    }

    /// How long since the last element arrived, or `None` if the receipt is empty.
    fn receipt_idle_for(&self) -> Option<std::time::Duration> {
        self.last_element_at
            .lock()
            .unwrap()
            .map(|t| t.elapsed())
            .filter(|_| !self.elements.lock().unwrap().is_empty())
    }
}

/// Pick the LAN IPv4 a POS on the same network actually discovers for this
/// printer, by enumerating interface addresses from `ifconfig` and choosing a
/// private address, preferring 192.168/16, then 10/8, then 172.16/12.
///
/// We deliberately do NOT use the "UDP connect to a public host" trick: with a
/// split-tunnel corporate VPN (e.g. corplink) the route to the internet can
/// leave via the VPN, yielding a 100.64/10 (CGNAT) address no POS can reach —
/// while the real LAN address sits on en0/Wi-Fi.
fn lan_ip_from_ifconfig() -> Option<String> {
    let output = std::process::Command::new("ifconfig").output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut best: Option<(u8, String)> = None;
    for line in text.lines() {
        let rest = match line.trim().strip_prefix("inet ") {
            Some(r) => r,
            None => continue,
        };
        let ip = match rest.split_whitespace().next() {
            Some(s) => s.to_string(),
            None => continue,
        };
        let octets: Vec<u8> = ip.split('.').filter_map(|s| s.parse().ok()).collect();
        if octets.len() != 4 {
            continue;
        }
        let (a, b) = (octets[0], octets[1]);
        let pri = match (a, b) {
            _ if a == 127 => continue,                            // loopback
            _ if a == 169 && b == 254 => continue,                // link-local
            _ if a == 100 && (64..=127).contains(&b) => continue, // CGNAT / VPN / Tailscale
            (192, 168) => 0u8,
            (10, _) => 1,
            (172, x) if (16..=31).contains(&x) => 2,
            _ => continue, // not a private LAN address
        };
        if best.as_ref().is_none_or(|(p, _)| pri < *p) {
            best = Some((pri, ip));
        }
    }
    best.map(|(_, ip)| ip)
}

/// The LAN IP shown in the UI. Falls back to the OS default-route source
/// address only if no private LAN address is found.
fn detect_lan_ip() -> Option<String> {
    if let Some(ip) = lan_ip_from_ifconfig() {
        return Some(ip);
    }
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    if ip.is_loopback() {
        None
    } else {
        Some(ip.to_string())
    }
}

/// Default RAW/JetDirect thermal-printer port; the de-facto standard a POS sends to.
const DEFAULT_PORT: &str = "9100";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const POPOVER_EDGE_MARGIN: f32 = 8.0;
const POPOVER_FRAME_MARGIN: f32 = 14.0;
const POPOVER_GAP: f32 = 6.0;

/// Parse `--bind <addr>` (or `--bind=<addr>`) into a normalized `host:port`.
///
/// Accepted forms: `IP` (port defaults to 9100), `IP:PORT`, `:PORT`. When the
/// flag is absent we bind THIS Mac's detected LAN IP **specifically** (e.g.
/// `192.168.0.104:9100`), not the `0.0.0.0` wildcard.
///
/// Why not the wildcard: a wildcard listener is a catch-all. With several
/// simulators running (each on its own alias IP) and one closed, print jobs
/// aimed at the closed instance's IP would silently fall through to the wildcard
/// listener — the wrong printer. Binding a specific address means a closed
/// instance's IP simply refuses connections. Falls back to `0.0.0.0` only when
/// no LAN IP can be detected (offline).
///
/// To run several simulators on one Mac, each gets its own IP on the SAME port
/// (the "+ New printer" button automates this via `--bind <ip>` + an alias).
/// Two listeners coexist as long as their local address differs. IPv4 only.
fn parse_bind_addr() -> String {
    let mut raw: Option<String> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == "--bind" {
            raw = args.next();
            break;
        } else if let Some(v) = a.strip_prefix("--bind=") {
            raw = Some(v.to_string());
            break;
        }
    }
    match raw {
        Some(r) if !r.is_empty() => normalize_bind(Some(r)),
        _ => match detect_lan_ip() {
            Some(ip) => format!("{}:{}", ip, DEFAULT_PORT),
            None => format!("0.0.0.0:{}", DEFAULT_PORT),
        },
    }
}

/// Pure normalization of a `--bind` value into `host:port` (see `parse_bind_addr`).
fn normalize_bind(raw: Option<String>) -> String {
    let raw = match raw {
        Some(r) if !r.is_empty() => r,
        _ => return format!("0.0.0.0:{}", DEFAULT_PORT),
    };
    if let Some(rest) = raw.strip_prefix(':') {
        // ":9100" -> bind every interface on that port
        format!("0.0.0.0:{}", rest)
    } else if raw.contains(':') {
        raw // "ip:port" used as-is
    } else {
        format!("{}:{}", raw, DEFAULT_PORT) // bare "ip" -> default port
    }
}

/// Split a normalized `host:port` into its parts, defaulting a missing port.
fn split_host_port(addr: &str) -> (&str, &str) {
    addr.rsplit_once(':').unwrap_or((addr, DEFAULT_PORT))
}

/// The address to SHOW the user (window title / UI hint). For a wildcard bind
/// (`0.0.0.0`) we substitute the detected LAN IP so a POS knows where to send;
/// an explicit IP is shown as-is.
fn display_addr_for(bind_addr: &str) -> String {
    let (host, port) = split_host_port(bind_addr);
    let host = if host == "0.0.0.0" || host.is_empty() {
        detect_lan_ip().unwrap_or_else(|| "127.0.0.1".to_string())
    } else {
        host.to_string()
    };
    format!("{}:{}", host, port)
}

// ----------------------------------------------------------------------------
// In-app multi-instance support
//
// With the port fixed at 9100, each extra simulator on one Mac needs its own
// local IP. The "New printer" popover adds a temporary alias IP (via an admin
// password prompt — no Terminal) and launches another window bound to it.
// ----------------------------------------------------------------------------

/// Convert an ifconfig hex netmask like `0xffffff00` to dotted `255.255.255.0`.
fn hex_netmask_to_dotted(hex: &str) -> Option<String> {
    let h = hex.strip_prefix("0x").unwrap_or(hex);
    let v = u32::from_str_radix(h, 16).ok()?;
    Some(format!(
        "{}.{}.{}.{}",
        (v >> 24) & 0xff,
        (v >> 16) & 0xff,
        (v >> 8) & 0xff,
        v & 0xff
    ))
}

/// Find the interface name and netmask currently carrying `ip` by parsing
/// `ifconfig`: an unindented `enN: flags=...` header precedes indented
/// `inet <ip> netmask 0x... ...` lines. Returns `(iface, netmask_dotted)`.
fn iface_for_ip(ip: &str) -> Option<(String, String)> {
    let output = std::process::Command::new("ifconfig").output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let mut cur: Option<String> = None;
    for line in text.lines() {
        let is_header = !line.starts_with([' ', '\t']) && line.contains(':');
        if is_header {
            cur = line.split(':').next().map(|s| s.to_string());
            continue;
        }
        let rest = match line.trim().strip_prefix("inet ") {
            Some(r) => r,
            None => continue,
        };
        let toks: Vec<&str> = rest.split_whitespace().collect();
        if toks.first() != Some(&ip) {
            continue;
        }
        let netmask = toks
            .iter()
            .position(|t| *t == "netmask")
            .and_then(|i| toks.get(i + 1))
            .and_then(|h| hex_netmask_to_dotted(h))
            .unwrap_or_else(|| "255.255.255.0".to_string());
        return Some((cur?, netmask));
    }
    None
}

/// Every IPv4 address currently configured on the machine (one per `inet` line).
fn local_ipv4_addrs() -> Vec<String> {
    let mut addrs = Vec::new();
    if let Ok(output) = std::process::Command::new("ifconfig").output() {
        let text = String::from_utf8_lossy(&output.stdout);
        for line in text.lines() {
            if let Some(rest) = line.trim().strip_prefix("inet ") {
                if let Some(ip) = rest.split_whitespace().next() {
                    addrs.push(ip.to_string());
                }
            }
        }
    }
    addrs
}

/// Suggest a host address on the same /24 as `base` for the "add printer" field.
/// Just a starting point the user can edit; `.150` is usually above DHCP pools.
fn suggest_alias_ip(base: &str) -> String {
    let mut octets: Vec<&str> = base.split('.').collect();
    if octets.len() != 4 {
        return base.to_string();
    }
    octets[3] = if octets[3] == "150" { "151" } else { "150" };
    octets.join(".")
}

/// True if `s` is a 6-group colon-separated MAC address (e.g. `a1:b2:c3:d4:e5:f6`).
fn is_mac(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    parts.len() == 6
        && parts
            .iter()
            .all(|p| (1..=2).contains(&p.len()) && p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Heuristic: is `ip` currently in use on the LAN? It answers a ping, or leaves a
/// resolved MAC in the ARP cache (catches ping-silent but ARP-replying hosts).
/// Only well-supported macOS `ping` flags are used so a flag error can't be
/// misread as "free". Used to auto-pick a free address; not a hard guarantee.
fn ip_in_use(ip: &str) -> bool {
    let answered_ping = std::process::Command::new("ping")
        .args(["-c", "1", "-t", "1", ip])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if answered_ping {
        return true;
    }
    // The ping above also nudges the ARP cache; a resolved entry => host exists.
    if let Ok(o) = std::process::Command::new("arp").args(["-n", ip]).output() {
        let text = String::from_utf8_lossy(&o.stdout);
        return text.contains(" at ")
            && !text.contains("incomplete")
            && text.split_whitespace().any(is_mac);
    }
    false
}

/// Scan the local /24 for an address not assigned to this machine and not
/// answering on the network, returning the first free one. Prefers the high host
/// range (commonly outside DHCP pools). Probes are bounded so a busy network
/// can't hang the scan; returns None if nothing free is found within the budget.
fn find_free_ip(base: &str) -> Option<String> {
    let octets: Vec<&str> = base.split('.').collect();
    if octets.len() != 4 {
        return None;
    }
    let prefix = format!("{}.{}.{}", octets[0], octets[1], octets[2]);
    let locals = local_ipv4_addrs();
    // .150..=.250 first (usually free), then .2..=.149; cap total probes.
    let order = (150u16..=250).chain(2..=149);
    let mut probes = 0;
    for host in order {
        if probes >= 40 {
            break;
        }
        let cand = format!("{}.{}", prefix, host);
        if locals.iter().any(|a| a == &cand) {
            continue; // already on this machine
        }
        probes += 1;
        if !ip_in_use(&cand) {
            return Some(cand);
        }
    }
    None
}

/// Add a temporary alias IP to an interface, prompting for admin rights via a
/// native macOS password dialog (no Terminal). The alias is not persistent — it
/// disappears on reboot. (`Command` itself is cross-platform so this still
/// compiles on the Linux CI; only the runtime `osascript` call is macOS-only.)
///
/// The alias MUST use a /32 host netmask. On macOS a same-subnet alias added
/// with the interface's real mask (e.g. /24) installs the address but creates a
/// duplicate connected route and NO local (lo0) delivery route, so the alias is
/// unreachable — even from this machine. /32 installs it as a proper host
/// address that answers ARP and receives connections.
fn add_ip_alias(iface: &str, ip: &str) -> Result<(), String> {
    // The `netmask` keyword is required: a bare positional mask is parsed as the
    // broadcast address on macOS, leaving the real mask at the interface's /24 —
    // which is exactly what makes the alias unreachable.
    let shell_cmd = format!("ifconfig {} alias {} netmask 255.255.255.255", iface, ip);
    let script = format!(
        "do shell script \"{}\" with administrator privileges",
        shell_cmd
    );
    let output = std::process::Command::new("osascript")
        .arg("-e")
        .arg(&script)
        .output()
        .map_err(|e| format!("Couldn't run osascript: {}", e))?;
    if output.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&output.stderr);
    if err.contains("-128") {
        Err("Cancelled — password not entered.".to_string())
    } else {
        Err(format!("Couldn't add {}: {}", ip, err.trim()))
    }
}

/// Remove an alias IP this instance added (mirror of `add_ip_alias`), so a closed
/// printer's address fully disappears instead of just refusing on :9100. Prompts
/// for admin rights. Best-effort: only called for aliases WE created, and skipped
/// entirely on a force-kill (aliases also clear on the next reboot).
fn remove_ip_alias(iface: &str, ip: &str) -> Result<(), String> {
    let shell_cmd = format!("ifconfig {} -alias {}", iface, ip);
    let script = format!(
        "do shell script \"{}\" with administrator privileges",
        shell_cmd
    );
    let output = std::process::Command::new("osascript")
        .arg("-e")
        .arg(&script)
        .output()
        .map_err(|e| format!("Couldn't run osascript: {}", e))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_string())
    }
}

/// Launch another independent simulator window bound to `bind` (e.g.
/// `192.168.0.150:9100`). Inside a `.app` bundle we use `open -n` so macOS
/// treats it as a separate app (own Dock tile + window); otherwise we exec the
/// binary directly (e.g. `cargo run`). When `owns_alias` is set, the child is
/// told (via `--owns-alias`) to remove its bind IP on close.
fn spawn_another_instance(bind: &str, owns_alias: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let app_bundle = exe
        .ancestors()
        .nth(3)
        .filter(|p| p.extension().map(|e| e == "app").unwrap_or(false));
    let mut args: Vec<&str> = vec!["--bind", bind];
    if owns_alias {
        args.push("--owns-alias");
    }
    let result = if let Some(app) = app_bundle {
        std::process::Command::new("open")
            .arg("-n")
            .arg(app)
            .arg("--args")
            .args(&args)
            .spawn()
    } else {
        std::process::Command::new(&exe).args(&args).spawn()
    };
    result
        .map(|_| ())
        .map_err(|e| format!("Couldn't launch: {}", e))
}

/// Load the bundled AppIcon.icns into a retained NSImage*. Returns 0 on failure.
///
/// eframe/winit on macOS keeps resetting the *running* app's Dock tile to a
/// default icon, so the bundle's CFBundleIconFile never shows while running.
/// We load the icon once here and re-apply it every frame (see apply_dock_icon).
#[cfg(target_os = "macos")]
fn load_app_icon() -> usize {
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};

    // <bundle>/Contents/MacOS/escpresso -> <bundle>/Contents/Resources/AppIcon.icns
    let icns = match std::env::current_exe() {
        Ok(exe) => exe
            .parent()
            .and_then(|macos| macos.parent())
            .map(|contents| contents.join("Resources").join("AppIcon.icns")),
        Err(_) => return 0,
    };
    let icns = match icns {
        Some(p) if p.exists() => p,
        _ => return 0,
    };
    let path = match icns.to_str() {
        Some(s) => s,
        None => return 0,
    };
    let cstr = match std::ffi::CString::new(path) {
        Ok(c) => c,
        Err(_) => return 0,
    };
    unsafe {
        let ns_path: *mut Object = msg_send![class!(NSString), stringWithUTF8String: cstr.as_ptr()];
        if ns_path.is_null() {
            return 0;
        }
        let image: *mut Object = msg_send![class!(NSImage), alloc];
        let image: *mut Object = msg_send![image, initWithContentsOfFile: ns_path];
        if image.is_null() {
            return 0;
        }
        // Retain for the whole process lifetime; re-applied every frame.
        let _: *mut Object = msg_send![image, retain];
        image as usize
    }
}

/// Re-assert the Dock icon. Cheap (one objc call, no disk I/O); called every
/// frame to beat winit, which otherwise resets the Dock tile to a default icon.
#[cfg(target_os = "macos")]
fn apply_dock_icon(image_ptr: usize) {
    if image_ptr == 0 {
        return;
    }
    use objc::runtime::Object;
    use objc::{class, msg_send, sel, sel_impl};
    unsafe {
        let app: *mut Object = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, setApplicationIconImage: image_ptr as *mut Object];
    }
}

struct VirtualEscPosApp {
    state: AppState,
    /// The `host:port` to show in the title/UI so the address a POS sends to is
    /// visible. Mirrors the actual bind target (LAN IP substituted for wildcard).
    listen_addr: String,
    /// Retained NSImage* for the Dock icon, re-applied every frame because winit
    /// keeps resetting the running app's Dock tile to a default icon.
    #[cfg(target_os = "macos")]
    dock_icon_ptr: usize,
    /// Screenshot/export settings (persisted across runs when "remember" is on).
    shot: ScreenshotSettings,
    /// Whether the screenshot settings popover is open.
    show_shot_settings: bool,
    /// Set by the toolbar/popover buttons; a capture starts at the end of `update`
    /// (after the central panel has run, so the receipt metrics below are current).
    pending_capture: bool,
    /// The capture in flight, advanced one tile per frame. While this is `Some`,
    /// the buttons and Cmd+S refuse to start another one.
    capture: Option<CaptureJob>,
    /// Receipt content metrics recorded each frame from the live ScrollArea,
    /// used to size the off-screen render and pick the visible row range.
    last_content_h: f32,
    last_scroll_y: f32,
    last_view_h: f32,
    /// Outcome of the last capture, shown in the toolbar and the popover.
    shot_status: Option<ShotStatus>,
    /// glow context from eframe, used for off-screen rendering.
    gl: Option<Arc<eframe::glow::Context>>,
    /// Dedicated egui context for off-screen receipt rendering (font atlas cached).
    offscreen: Option<egui::Context>,
    /// egui_glow painter bound to `gl`, lazily created and reused across captures.
    shot_painter: Option<egui_glow::Painter>,
    /// Automation hook: when ESCPRESSO_AUTOSHOT is set, auto-save a PNG once a
    /// receipt has arrived (lets a script turn ESC/POS input into an image file).
    autoshot: bool,
    autoshot_fired: bool,
    /// "New printer" popover: opens another simulator window bound to a fresh IP
    /// on the same port, adding the IP via an admin prompt (no Terminal).
    show_new_printer: bool,
    /// Editable target IP for the new instance.
    new_printer_ip: String,
    /// Interface the alias is added to (e.g. `en0`); computed when the popover opens.
    new_printer_iface: Option<String>,
    /// Result of the last add/open attempt: `(success, message)`.
    new_printer_status: Option<(bool, String)>,
    /// Receiver for the background add-alias + spawn worker; `Some` while in flight.
    new_printer_pending: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// Receiver for the background "find a free IP" scan; `Some` while scanning.
    new_printer_scan: Option<std::sync::mpsc::Receiver<Option<String>>>,
    /// The alias IP this instance owns and should remove on close (set when the
    /// process was spawned with `--owns-alias`). `None` for the first instance,
    /// which binds a pre-existing IP it must not touch.
    cleanup_alias: Option<String>,
}

impl VirtualEscPosApp {
    fn new(
        cc: &eframe::CreationContext,
        state: AppState,
        listen_addr: String,
        cleanup_alias: Option<String>,
    ) -> Self {
        state.set_repaint_context(&cc.egui_ctx);
        Self {
            state,
            listen_addr,
            cleanup_alias,
            #[cfg(target_os = "macos")]
            dock_icon_ptr: load_app_icon(),
            shot: ScreenshotSettings::load(),
            show_shot_settings: false,
            pending_capture: false,
            capture: None,
            last_content_h: 0.0,
            last_scroll_y: 0.0,
            last_view_h: 0.0,
            shot_status: None,
            gl: cc.gl.clone(),
            offscreen: None,
            shot_painter: None,
            autoshot: std::env::var_os("ESCPRESSO_AUTOSHOT").is_some(),
            autoshot_fired: false,
            show_new_printer: false,
            new_printer_ip: String::new(),
            new_printer_iface: None,
            new_printer_status: None,
            new_printer_pending: None,
            new_printer_scan: None,
        }
    }
}

impl eframe::App for VirtualEscPosApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        // winit resets the Dock tile every frame; re-assert our icon each frame.
        #[cfg(target_os = "macos")]
        apply_dock_icon(self.dock_icon_ptr);

        // Cmd+S / Ctrl+S saves the receipt as a PNG using the current settings.
        // Ignored while a capture is already running, so held keys and impatient
        // repeats can't queue up a pile of duplicate files.
        if self.capture.is_none()
            && ctx.input(|i| i.modifiers.command && i.key_pressed(egui::Key::S))
        {
            self.pending_capture = true;
        }

        // Force light mode, ignoring OS dark mode
        ctx.set_visuals(egui::Visuals::light());

        let mut style = (*ctx.style()).clone();
        style.visuals.panel_fill = egui::Color32::WHITE;
        style.visuals.window_fill = egui::Color32::WHITE;
        style.visuals.popup_shadow = egui::epaint::Shadow::NONE;
        style.visuals.widgets.noninteractive.fg_stroke.color = egui::Color32::BLACK;
        style.visuals.widgets.noninteractive.bg_fill = egui::Color32::WHITE;
        style.visuals.widgets.inactive.fg_stroke.color = egui::Color32::BLACK;
        style.visuals.widgets.inactive.bg_fill = egui::Color32::from_gray(245);
        style.visuals.widgets.active.fg_stroke.color = egui::Color32::BLACK;
        style.visuals.widgets.active.bg_fill = egui::Color32::from_gray(230);
        style.visuals.widgets.hovered.fg_stroke.color = egui::Color32::BLACK;
        style.visuals.widgets.hovered.bg_fill = egui::Color32::from_gray(250);
        style.visuals.widgets.open.fg_stroke.color = egui::Color32::BLACK;
        style.visuals.widgets.open.bg_fill = egui::Color32::from_gray(250);
        style.visuals.extreme_bg_color = egui::Color32::WHITE;
        style.visuals.faint_bg_color = egui::Color32::from_gray(250);
        style.visuals.selection.bg_fill = egui::Color32::from_gray(248);
        style.visuals.selection.stroke.color = egui::Color32::BLACK;
        ctx.set_style(style);

        let mut current_paper_size = *self.state.paper_size.lock().unwrap();
        let mut paper_size_changed = false;
        let listen_addr = self.listen_addr.clone();
        // Captured rects so popovers can anchor under their trigger buttons.
        let mut gear_rect: Option<egui::Rect> = None;
        let mut new_printer_rect: Option<egui::Rect> = None;

        let menu_out = egui::TopBottomPanel::top("menu_bar")
            .frame(
                egui::Frame::none()
                    .fill(egui::Color32::WHITE)
                    .inner_margin(egui::Margin::symmetric(8.0, 6.0)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = egui::vec2(8.0, 6.0);
                ui.horizontal(|ui| {
                    ui.scope(|ui| {
                        let style = ui.style_mut();
                        // Dropdown button (inactive state)
                        style.visuals.widgets.inactive.weak_bg_fill = egui::Color32::from_gray(245);
                        style.visuals.widgets.inactive.bg_fill = egui::Color32::from_gray(245);
                        style.visuals.widgets.inactive.fg_stroke.color = egui::Color32::BLACK;

                        // Noninteractive (selected items with checkmark)
                        style.visuals.widgets.noninteractive.weak_bg_fill =
                            egui::Color32::from_gray(248);
                        style.visuals.widgets.noninteractive.bg_fill =
                            egui::Color32::from_gray(248);
                        style.visuals.widgets.noninteractive.fg_stroke.color = egui::Color32::BLACK;

                        // Hover state
                        style.visuals.widgets.hovered.weak_bg_fill = egui::Color32::from_gray(250);
                        style.visuals.widgets.hovered.bg_fill = egui::Color32::from_gray(250);
                        style.visuals.widgets.hovered.fg_stroke.color = egui::Color32::BLACK;

                        // Active/clicked state
                        style.visuals.widgets.active.weak_bg_fill = egui::Color32::from_gray(240);
                        style.visuals.widgets.active.bg_fill = egui::Color32::from_gray(240);
                        style.visuals.widgets.active.fg_stroke.color = egui::Color32::BLACK;

                        // Open state
                        style.visuals.widgets.open.weak_bg_fill = egui::Color32::from_gray(250);
                        style.visuals.widgets.open.bg_fill = egui::Color32::from_gray(250);
                        style.visuals.widgets.open.fg_stroke.color = egui::Color32::BLACK;

                        // Selection highlight
                        style.visuals.selection.bg_fill = egui::Color32::from_gray(248);
                        style.visuals.selection.stroke.color = egui::Color32::BLACK;

                        egui::ComboBox::from_id_salt("paper_size")
                            .selected_text(current_paper_size.label())
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_value(
                                        &mut current_paper_size,
                                        PaperSize::Size58mm,
                                        "58mm",
                                    )
                                    .clicked()
                                {
                                    let old_size = *self.state.paper_size.lock().unwrap();
                                    if old_size != PaperSize::Size58mm {
                                        *self.state.paper_size.lock().unwrap() =
                                            PaperSize::Size58mm;
                                        paper_size_changed = true;
                                    }
                                }
                                if ui
                                    .selectable_value(
                                        &mut current_paper_size,
                                        PaperSize::Size80mm,
                                        "80mm",
                                    )
                                    .clicked()
                                {
                                    let old_size = *self.state.paper_size.lock().unwrap();
                                    if old_size != PaperSize::Size80mm {
                                        *self.state.paper_size.lock().unwrap() =
                                            PaperSize::Size80mm;
                                        paper_size_changed = true;
                                    }
                                }
                            });
                    });

                    ui.separator();

                    // Clear button
                    ui.scope(|ui| {
                        let style = ui.style_mut();
                        style.visuals.widgets.inactive.weak_bg_fill =
                            egui::Color32::from_rgb(245, 245, 245);
                        style.visuals.widgets.inactive.bg_fill =
                            egui::Color32::from_rgb(245, 245, 245);
                        style.visuals.widgets.inactive.fg_stroke.color = egui::Color32::BLACK;
                        style.visuals.widgets.hovered.weak_bg_fill =
                            egui::Color32::from_rgb(230, 230, 230);
                        style.visuals.widgets.hovered.bg_fill =
                            egui::Color32::from_rgb(230, 230, 230);
                        style.visuals.widgets.active.weak_bg_fill =
                            egui::Color32::from_rgb(210, 210, 210);
                        style.visuals.widgets.active.bg_fill =
                            egui::Color32::from_rgb(210, 210, 210);

                        if ui.button("Clear").clicked() {
                            self.state.clear_receipt();
                        }
                    });

                    // Open another simulator window on a new IP (same port).
                    let plus = ui
                        .button("+ New printer")
                        .on_hover_text("Run another simulator on a new IP, same port");
                    if plus.clicked() {
                        self.show_new_printer = !self.show_new_printer;
                        if self.show_new_printer {
                            if let Some(ip) = detect_lan_ip() {
                                self.new_printer_iface = iface_for_ip(&ip).map(|(n, _)| n);
                                // Instant guess, then auto-scan for a verified-free IP.
                                if self.new_printer_ip.is_empty() {
                                    self.new_printer_ip = suggest_alias_ip(&ip);
                                }
                            }
                            self.start_ip_scan();
                        }
                    }
                    new_printer_rect = Some(plus.rect);

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Gear toggles the screenshot settings popover (shows active).
                        let gear = shot_icon_toggle(ui, "\u{2699}", self.show_shot_settings);
                        if gear.clicked() {
                            self.show_shot_settings = !self.show_shot_settings;
                        }
                        gear_rect = Some(gear.rect);
                        // While capturing, the button is replaced by its progress bar:
                        // there is nothing to click, so repeat clicks can't pile up.
                        if let Some(job) = &self.capture {
                            shot_progress_bar(ui, job.progress());
                        } else if shot_primary_button(ui, "Save PNG").clicked() {
                            self.pending_capture = true;
                        }
                        // Result of the last capture, in the toolbar rather than
                        // hidden inside the settings popover.
                        if self.capture.is_none() {
                            shot_status_label(ui, self.shot_status.as_ref());
                        }
                    });
                });
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(
                        egui::Color32::DARK_GRAY,
                        format!(
                            "v{}  |  {} cpl  |  {}",
                            APP_VERSION,
                            current_paper_size.chars_per_line(),
                            listen_addr
                        ),
                    );
                });
            });
        let menu_rect = menu_out.response.rect;

        // Clear receipt when paper size changes
        if paper_size_changed {
            self.state.clear_receipt();
        }

        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(egui::Color32::from_gray(245)))
            .show(ctx, |ui| {
                let connections = self.state.connections.lock().unwrap();
                if !connections.is_empty() {
                    ui.label(format!("Active connections: {}", connections.len()));
                    for conn in connections.iter() {
                        ui.label(conn);
                    }
                    ui.separator();
                }
                drop(connections);

                // Fixed width scroll area matching 80mm receipt paper
                let printer_width_px = current_paper_size.width_px();

                // Center the receipt area horizontally
                ui.vertical_centered(|ui| {
                    ui.set_width(printer_width_px + 2.0); // +2 for border

                    // Receipt paper frame with border
                    egui::Frame::none()
                        .fill(egui::Color32::WHITE)
                        .stroke(egui::Stroke::new(1.0, egui::Color32::from_gray(200)))
                        .inner_margin(0.0)
                        .show(ui, |ui| {
                            let scroll_out = egui::ScrollArea::vertical()
                                .auto_shrink([false; 2])
                                .max_height(ui.available_height())
                                .show(ui, |ui| {
                                    ui.set_width(printer_width_px);
                                    let elements = self.state.elements.lock().unwrap();

                                    if elements.is_empty() {
                                        ui.add_space(100.0);
                                        ui.vertical_centered(|ui| {
                                            ui.colored_label(
                                                egui::Color32::DARK_GRAY,
                                                "Receipt empty",
                                            );
                                            ui.add_space(10.0);
                                            ui.colored_label(
                                                egui::Color32::GRAY,
                                                format!("Send print jobs to {}", listen_addr),
                                            );
                                            if paper_size_changed {
                                                ui.add_space(5.0);
                                                ui.colored_label(
                                                    egui::Color32::from_rgb(200, 150, 0),
                                                    format!(
                                                        "Paper size changed to {}",
                                                        current_paper_size.label()
                                                    ),
                                                );
                                            }
                                        });
                                    }

                                    paint_receipt_contents(ui, &elements, current_paper_size);
                                });
                            // Record receipt metrics for the off-screen screenshot renderer.
                            self.last_content_h = scroll_out.content_size.y;
                            self.last_scroll_y = scroll_out.state.offset.y;
                            self.last_view_h = scroll_out.inner_rect.height();
                        });
                });
            });

        // Screenshot settings popover: a bubble anchored directly under the gear.
        if self.show_shot_settings {
            if let Some(rect) = gear_rect {
                const POPOVER_W: f32 = 330.0;
                let pos = popover_pos_below_right_aligned(
                    rect,
                    popover_outer_width(POPOVER_W),
                    menu_rect,
                );
                egui::Area::new(egui::Id::new("shot_popover"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        egui::Frame::popup(&ctx.style())
                            .inner_margin(egui::Margin::same(POPOVER_FRAME_MARGIN))
                            .rounding(egui::Rounding::same(10.0))
                            .show(ui, |ui| {
                                ui.set_width(POPOVER_W);
                                self.screenshot_settings_ui(ui);
                            });
                    });
            }
        }

        // Collect the result of the background add-alias + spawn worker, if any
        // (done in two steps to avoid holding a borrow while reassigning).
        let mut new_printer_done: Option<Result<String, String>> = None;
        if let Some(rx) = &self.new_printer_pending {
            if let Ok(res) = rx.try_recv() {
                new_printer_done = Some(res);
            }
        }
        if let Some(res) = new_printer_done {
            self.new_printer_pending = None;
            match res {
                Ok(msg) => {
                    self.new_printer_status = Some((true, msg));
                    // Auto-pick the next free address so adding several is quick.
                    self.start_ip_scan();
                }
                Err(e) => self.new_printer_status = Some((false, e)),
            }
        }

        // Collect the result of the background "find a free IP" scan, if any.
        let mut scan_done: Option<Option<String>> = None;
        if let Some(rx) = &self.new_printer_scan {
            if let Ok(res) = rx.try_recv() {
                scan_done = Some(res);
            }
        }
        if let Some(res) = scan_done {
            self.new_printer_scan = None;
            match res {
                Some(ip) => {
                    self.new_printer_ip = ip;
                    self.new_printer_status = Some((true, "Auto-selected a free address.".into()));
                }
                None => {
                    self.new_printer_status =
                        Some((false, "Couldn't auto-find a free IP — enter one.".into()));
                }
            }
        }

        if self.show_new_printer {
            if let Some(rect) = new_printer_rect {
                const NP_W: f32 = 320.0;
                let pos =
                    popover_pos_below_left_aligned(rect, popover_outer_width(NP_W), menu_rect);
                egui::Area::new(egui::Id::new("new_printer_popover"))
                    .order(egui::Order::Foreground)
                    .fixed_pos(pos)
                    .show(ctx, |ui| {
                        egui::Frame::popup(&ctx.style())
                            .inner_margin(egui::Margin::same(POPOVER_FRAME_MARGIN))
                            .rounding(egui::Rounding::same(10.0))
                            .show(ui, |ui| {
                                ui.set_width(NP_W);
                                self.new_printer_ui(ui);
                            });
                    });
            }
        }

        // Automation hook: auto-capture once a receipt has finished arriving.
        if self.autoshot && !self.autoshot_fired {
            match autoshot_step(self.state.receipt_idle_for()) {
                AutoshotStep::Wait => {}
                // Nothing else may ask for a repaint while the receipt is quiet, so
                // schedule the frame that will fire the capture.
                AutoshotStep::CheckAgainIn(d) => ctx.request_repaint_after(d),
                AutoshotStep::Fire => {
                    self.autoshot_fired = true;
                    self.pending_capture = true;
                }
            }
        }

        // Start a requested capture after the central panel has rendered this frame,
        // so the recorded receipt height/offset are current. Then advance whatever
        // capture is in flight by one tile.
        if self.pending_capture {
            self.pending_capture = false;
            if self.capture.is_none() {
                self.begin_capture();
            }
        }
        self.drive_capture(ctx);
    }

    /// On graceful shutdown (window closed / Cmd-Q), drop the alias IP this
    /// instance owns so the closed printer's address fully disappears — not just
    /// refuses on :9100. Prompts once for the Mac password (mirrors adding it).
    /// Skipped on force-kill; aliases also clear on the next reboot.
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Abandon a capture that's still running: dropping the job drops the sender,
        // which makes the encoder bail out and remove its part file. Give it a
        // moment to do so, or the process exits first and leaves the part behind.
        if let Some(job) = self.capture.take() {
            let result = job.result;
            drop(job.tx);
            let _ = result.recv_timeout(std::time::Duration::from_millis(500));
        }

        if let Some(ip) = self.cleanup_alias.take() {
            // Safety net: never remove loopback or this Mac's primary LAN IP,
            // even if somehow flagged. We only ever own aliases we created.
            let is_loopback = ip.starts_with("127.");
            let is_primary = detect_lan_ip().as_deref() == Some(ip.as_str());
            if !is_loopback && !is_primary {
                if let Some((iface, _)) = iface_for_ip(&ip) {
                    let _ = remove_ip_alias(&iface, &ip);
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_raster_image(
    ui: &mut egui::Ui,
    width: usize,
    height: usize,
    data: &[u8],
    offset: u16,
    density: u8,
    alignment: &Alignment,
    printer_width_px: f32,
    bytes_per_line: usize,
    print_area_width: u16,
) {
    // Use the actual bytes_per_line from the command, not recalculated
    let mut pixels = Vec::with_capacity(width * height);

    // Apply density/darkness control to raster images
    // Density 0-8 maps to different gray levels for lighter/darker printing
    let ink_color = match density {
        0 => egui::Color32::from_gray(180), // Very light
        1 => egui::Color32::from_gray(130), // Light
        2 => egui::Color32::from_gray(80),  // Slightly light
        _ => egui::Color32::BLACK,          // 3-8: normal black
    };

    for y in 0..height {
        for x in 0..width {
            let byte_idx = y * bytes_per_line + (x / 8);
            // MSB-first bit order: bit 7 (0x80) is leftmost pixel, bit 0 (0x01) is rightmost
            let bit_idx = 7 - (x % 8);

            if byte_idx < data.len() {
                let bit = (data[byte_idx] >> bit_idx) & 1;
                // Standard ESC/POS: 1=black (printed), 0=white (not printed)
                if bit == 1 {
                    pixels.push(ink_color); // Bit 1 = black
                } else {
                    pixels.push(egui::Color32::WHITE); // Bit 0 = white
                }
            } else {
                pixels.push(egui::Color32::WHITE);
            }
        }
    }

    let image = egui::ColorImage {
        size: [width, height],
        pixels,
    };

    let texture = ui.ctx().load_texture(
        format!("raster_{}x{}_{}", width, height, offset),
        image,
        egui::TextureOptions::NEAREST,
    );

    // Use print_area_width (GS W) for alignment when set,
    // otherwise fall back to full printer width
    let effective_width = if print_area_width > 0 {
        print_area_width as f32
    } else {
        printer_width_px
    };

    // Scale up the image for better visibility (thermal printers are 203 DPI, screens are ~96 DPI)
    // Use adaptive scaling: small images (text) get 3x, large images (logos) get 1x
    // Clamp so the image never exceeds the printable area
    let scale_factor = if width > 300 || height > 150 {
        1.0
    } else {
        3.0_f32.min(effective_width / width as f32)
    };
    let display_width = width as f32 * scale_factor;
    let display_height = height as f32 * scale_factor;

    // Allocate full printer width for proper alignment
    let (rect, _) = ui.allocate_exact_size(
        egui::vec2(printer_width_px, display_height),
        egui::Sense::hover(),
    );

    // Center the printable area within the paper width
    let area_offset = if print_area_width > 0 {
        (printer_width_px - print_area_width as f32) / 2.0
    } else {
        0.0
    };

    // Calculate horizontal position based on alignment and offset
    // For CENTER/RIGHT, center the printable area within the paper.
    // For LEFT, use left edge only.
    let x_offset = match alignment {
        Alignment::Left => offset as f32 * scale_factor,
        Alignment::Center => {
            area_offset + (effective_width - display_width) / 2.0 + offset as f32 * scale_factor
        }
        Alignment::Right => {
            area_offset + effective_width - display_width - offset as f32 * scale_factor
        }
    };

    let pos = egui::pos2(rect.left() + x_offset, rect.top());
    let size = egui::vec2(display_width, display_height);

    ui.painter().image(
        texture.id(),
        egui::Rect::from_min_size(pos, size),
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        egui::Color32::WHITE,
    );
}

fn render_qr_code(
    ui: &mut egui::Ui,
    data: &str,
    size: usize,
    alignment: &Alignment,
    offset: u16,
    print_area_width: u16,
    printer_width_px: f32,
) {
    match QrCode::new(data.as_bytes()) {
        Ok(qr) => {
            let colors = qr.to_colors();
            let width = qr.width();
            let module_size = size.clamp(1, 8);
            let pixel_size = width * module_size;

            let mut pixels = Vec::with_capacity(pixel_size * pixel_size);

            for y in 0..width {
                for _ in 0..module_size {
                    for x in 0..width {
                        let idx = y * width + x;
                        let color = match colors[idx] {
                            QrColor::Dark => egui::Color32::BLACK,
                            QrColor::Light => egui::Color32::WHITE,
                        };
                        for _ in 0..module_size {
                            pixels.push(color);
                        }
                    }
                }
            }

            let image = egui::ColorImage {
                size: [pixel_size, pixel_size],
                pixels,
            };

            let texture = ui.ctx().load_texture(
                format!("qr_{}", data.chars().take(20).collect::<String>()),
                image,
                egui::TextureOptions::NEAREST,
            );

            let (rect, _) = ui.allocate_exact_size(
                egui::vec2(printer_width_px, pixel_size as f32),
                egui::Sense::hover(),
            );

            // Use print_area_width (GS W) for alignment when set,
            // otherwise fall back to full printer width
            let effective_width = if print_area_width > 0 {
                print_area_width as f32
            } else {
                printer_width_px
            };

            // Center the printable area within the paper width
            let area_offset = if print_area_width > 0 {
                (printer_width_px - print_area_width as f32) / 2.0
            } else {
                0.0
            };

            // Calculate base position from alignment
            // For CENTER/RIGHT, center the printable area within the paper.
            // For LEFT, use left edge only.
            let base_x = match alignment {
                Alignment::Left => 0.0,
                Alignment::Center => area_offset + (effective_width - pixel_size as f32) / 2.0,
                Alignment::Right => area_offset + effective_width - pixel_size as f32,
            };

            // Apply horizontal offset (from ESC $ / ESC \ commands)
            let final_x = if offset > 0 { offset as f32 } else { base_x };

            let pos = egui::pos2(rect.left() + final_x, rect.top());
            let size = egui::vec2(pixel_size as f32, pixel_size as f32);

            ui.painter().image(
                texture.id(),
                egui::Rect::from_min_size(pos, size),
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                egui::Color32::WHITE,
            );
        }
        Err(e) => {
            ui.colored_label(egui::Color32::RED, format!("QR Code Error: {:?}", e));
        }
    }
}

async fn handle_client(
    mut socket: tokio::net::TcpStream,
    addr: std::net::SocketAddr,
    state: AppState,
    debug: bool,
) -> Result<()> {
    {
        let mut connections = state.connections.lock().unwrap();
        connections.push(format!("Connected: {}", addr));
    }
    state.request_repaint();

    let mut renderer = EscPosRenderer::new(debug);
    let mut buffer = vec![0u8; 8192];

    // Open file for raw data capture if debug enabled
    let mut raw_file = if debug {
        std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open("escpos_capture.raw")
            .ok()
    } else {
        None
    };

    loop {
        match socket.read(&mut buffer).await {
            Ok(0) => {
                let mut connections = state.connections.lock().unwrap();
                connections.retain(|c| !c.contains(&addr.to_string()));
                drop(connections);
                state.request_repaint();
                break;
            }
            Ok(n) => {
                // Save raw data if debug enabled
                if let Some(ref mut file) = raw_file {
                    use std::io::Write;
                    let _ = file.write_all(&buffer[..n]);
                }

                if debug {
                    eprintln!("[DEBUG] Received {} bytes: {:02X?}", n, &buffer[..n]);
                }

                if let Err(e) = renderer.process_data(&buffer[..n]) {
                    eprintln!("Error processing data: {}", e);
                }

                // Send any queued responses (status queries, etc.)
                let responses = renderer.take_responses();
                if !responses.is_empty() {
                    if debug {
                        eprintln!(
                            "[DEBUG] Sending {} response bytes: {:02X?}",
                            responses.len(),
                            responses
                        );
                    }
                    if let Err(e) = socket.write_all(&responses).await {
                        eprintln!("Error sending responses: {}", e);
                    }
                    if let Err(e) = socket.flush().await {
                        eprintln!("Error flushing socket: {}", e);
                    }
                }

                let new_elements = renderer.take_elements();
                if !new_elements.is_empty() {
                    let mut elements = state.elements.lock().unwrap();
                    elements.extend(new_elements);
                    drop(elements);
                    state.note_element_arrival();
                    state.request_repaint();
                }
            }
            Err(e) => {
                eprintln!("Error reading from socket: {}", e);
                break;
            }
        }
    }

    Ok(())
}

fn main() -> Result<()> {
    // Self-check: `escpresso --lan-ip` prints the detected LAN IP and exits.
    if std::env::args().any(|a| a == "--lan-ip") {
        println!(
            "{}",
            detect_lan_ip().unwrap_or_else(|| "127.0.0.1".to_string())
        );
        return Ok(());
    }
    if std::env::args().any(|a| a == "--help" || a == "-h") {
        print_help();
        return Ok(());
    }
    let debug = std::env::var("DEBUG").is_ok();
    // Where the RAW printer port listens. Defaults to 0.0.0.0:9100 (every
    // interface, single instance). Pass `--bind <ip>` to run several copies at
    // once, each on the same port but a different local IP.
    let bind_addr = parse_bind_addr();
    let display_addr = display_addr_for(&bind_addr);
    // If spawned by "+ New printer" (--owns-alias), remember the alias IP to
    // remove on close so a closed printer's address disappears entirely.
    let cleanup_alias = {
        let owns = std::env::args().any(|a| a == "--owns-alias");
        let (host, _) = split_host_port(&bind_addr);
        (owns && host != "0.0.0.0").then(|| host.to_string())
    };
    let state = AppState::new();
    let state_clone = state.clone();

    let server_addr = bind_addr.clone();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async {
            let (_, port) = split_host_port(&server_addr);
            let listener = match TcpListener::bind(&server_addr).await {
                Ok(listener) => listener,
                Err(e) => {
                    eprintln!("ERROR: Failed to bind to {}: {}", server_addr, e);
                    eprintln!("Could not listen on {}. Common causes:", server_addr);
                    eprintln!("  - Address already in use: stop the other instance, or");
                    eprintln!("    check what holds it:  lsof -i :{}", port);
                    eprintln!("  - Can't assign requested address: the IP isn't on this Mac.");
                    eprintln!(
                        "    Add it first, e.g.:  sudo ifconfig en0 alias <ip> 255.255.255.0 up"
                    );
                    eprintln!("  Tip: to run several simulators, bind each to a different IP on");
                    eprintln!(
                        "       the same port, e.g. --bind 192.168.1.50 and --bind 192.168.1.51"
                    );
                    std::process::exit(1);
                }
            };
            println!("TCP Server listening on {}", server_addr);
            if debug {
                eprintln!("[DEBUG] Debug mode enabled");
            }

            loop {
                match listener.accept().await {
                    Ok((socket, addr)) => {
                        let state = state_clone.clone();
                        let debug_flag = debug;
                        tokio::spawn(async move {
                            if let Err(e) = handle_client(socket, addr, state, debug_flag).await {
                                eprintln!("Error handling client {}: {}", addr, e);
                            }
                        });
                    }
                    Err(e) => {
                        eprintln!("Error accepting connection: {}", e);
                    }
                }
            }
        });
    });

    let default_width = PaperSize::Size80mm.width_px();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([default_width + 40.0, 800.0]) // Receipt width + padding
            .with_title(format!(
                "StoreHub LAN Thermal Printer Simulator v{}   —   {}",
                APP_VERSION, display_addr
            )),
        ..Default::default()
    };

    eframe::run_native(
        "StoreHub LAN Thermal Printer Simulator",
        options,
        Box::new(move |cc| {
            Ok(Box::new(VirtualEscPosApp::new(
                cc,
                state,
                display_addr,
                cleanup_alias,
            )))
        }),
    )
    .map_err(|e| anyhow::anyhow!("Failed to run app: {}", e))
}

/// Print CLI usage. Kept terse — the app is primarily a GUI.
fn print_help() {
    println!(
        "StoreHub LAN Thermal Printer Simulator v{version} (escpresso)\n\
         \n\
         USAGE:\n\
         \x20   escpresso [--bind <ip>[:<port>]]\n\
         \n\
         OPTIONS:\n\
         \x20   --bind <addr>   Address for the RAW printer port. Forms: IP, IP:PORT, :PORT.\n\
         \x20                   Default: this Mac's LAN IP on port {port} (a specific bind,\n\
         \x20                   not the 0.0.0.0 wildcard, so closed instances stop answering).\n\
         \x20   --lan-ip        Print the detected LAN IP and exit.\n\
         \x20   -h, --help      Show this help.\n\
         \n\
         RUN MULTIPLE SIMULATORS ON ONE MAC:\n\
         \x20   Each instance must bind a different local IP on the SAME port {port}.\n\
         \x20   1. Give the Mac extra IPs (real NIC, or /32 alias):\n\
         \x20        sudo ifconfig en0 alias 192.168.1.51 netmask 255.255.255.255\n\
         \x20   2. Launch one process per IP (open -n starts a second copy of the .app):\n\
         \x20        open -n \"StoreHub LAN Thermal Printer Simulator.app\" --args --bind 192.168.1.50\n\
         \x20        open -n \"StoreHub LAN Thermal Printer Simulator.app\" --args --bind 192.168.1.51\n\
         \x20   Point each POS at the matching IP:{port}.",
        version = APP_VERSION,
        port = DEFAULT_PORT
    );
}

/// Draw all receipt elements into `ui`. Shared by the live on-screen preview
/// and the off-screen screenshot renderer so both produce identical output.
fn paint_receipt_contents(ui: &mut egui::Ui, elements: &[ReceiptElement], paper_size: PaperSize) {
    let printer_width_px = paper_size.width_px();
    let printer_chars_per_line = paper_size.chars_per_line();
    // PM2 sends a receipt as many 24-dot-tall GS v 0 strips.
    // egui's default item_spacing.y inserts a gap between each
    // strip, tearing the stacked image. Strips must butt together.
    ui.spacing_mut().item_spacing.y = 0.0;
    for element in elements.iter() {
        match element {
            ReceiptElement::Text {
                content,
                bold,
                underline,
                double_width,
                double_height,
                inverted,
                alignment,
                density,
                offset,
                left_margin,
                character_spacing,
                double_strike,
                font,
                print_area_width,
            } => {
                let mut job = egui::text::LayoutJob::default();

                // Use print_area_width (GS W) for content sizing
                // when set, otherwise fall back to full printer width
                let effective_width = if *print_area_width > 0 {
                    *print_area_width as f32
                } else {
                    printer_width_px
                };

                // Calculate font size to fit chars per line
                // Measure actual monospace advance width ratio
                let char_width = effective_width / printer_chars_per_line as f32;
                let ref_size = 20.0_f32;
                let ref_galley = ui.fonts(|f| {
                    f.layout_job(egui::text::LayoutJob::simple_singleline(
                        "M".to_string(),
                        egui::FontId::monospace(ref_size),
                        egui::Color32::BLACK,
                    ))
                });
                let mono_ratio = ref_galley.size().x / ref_size;
                let base_font_size = char_width / mono_ratio;

                // Apply font selection (Font B is ~75% of Font A size)
                let font_multiplier = match font {
                    1 => 0.75, // Font B - smaller
                    2 => 0.65, // Font C - even smaller (if used)
                    _ => 1.0,  // Font A - standard
                };

                let mut size = base_font_size * font_multiplier;
                if *double_width || *double_height {
                    size = base_font_size * font_multiplier * 1.5;
                }

                // Always use monospace for consistent character widths
                // ESC/POS printers use fixed-width fonts
                // Bold will be rendered by egui's text rendering (stroke weight)
                let font_id = egui::FontId::monospace(size);

                // Apply bold, double-strike, and density
                let color = if *inverted {
                    egui::Color32::WHITE
                } else {
                    // Bold or double-strike makes text darker
                    if *bold || *double_strike {
                        egui::Color32::BLACK
                    } else {
                        match density {
                            0 => egui::Color32::LIGHT_GRAY,
                            1 => egui::Color32::GRAY,
                            2 => egui::Color32::DARK_GRAY,
                            _ => egui::Color32::BLACK, // 3-8: normal black
                        }
                    }
                };

                let bg_color = if *inverted {
                    egui::Color32::BLACK
                } else {
                    egui::Color32::TRANSPARENT
                };

                // Apply character spacing (ESC SP)
                let extra_letter_spacing = *character_spacing as f32;

                job.append(
                    content,
                    0.0,
                    egui::TextFormat {
                        font_id,
                        color,
                        background: bg_color,
                        underline: if *underline {
                            egui::Stroke::new(1.0, color)
                        } else {
                            egui::Stroke::NONE
                        },
                        extra_letter_spacing,
                        ..Default::default()
                    },
                );

                let galley = ui.fonts(|f| f.layout_job(job));

                // Allocate full width for 80mm receipt paper
                let line_height = galley.size().y;

                let (rect, _) = ui.allocate_exact_size(
                    egui::vec2(printer_width_px, line_height),
                    egui::Sense::hover(),
                );

                // Apply left margin (GS L)
                let margin_offset = *left_margin as f32;

                // Center the printable area within the paper
                let area_offset = if *print_area_width > 0 {
                    (printer_width_px - *print_area_width as f32) / 2.0
                } else {
                    0.0
                };

                // Calculate base position from alignment
                // All alignments use area_offset so content
                // stays within the GS W print area
                let base_x = match alignment {
                    Alignment::Left => rect.left() + area_offset + margin_offset,
                    Alignment::Center => {
                        rect.left()
                            + area_offset
                            + margin_offset
                            + (effective_width - galley.size().x - margin_offset) / 2.0
                    }
                    Alignment::Right => {
                        rect.left() + area_offset + effective_width - galley.size().x
                    }
                };

                // Apply horizontal offset (from ESC $ / ESC \ commands)
                // Offset is in pixels, add to base position
                let final_x = if *offset > 0 {
                    rect.left() + margin_offset + *offset as f32
                } else {
                    base_x
                };

                let pos = egui::pos2(final_x, rect.top());

                ui.painter().galley(pos, galley, color);
            }
            ReceiptElement::RasterImage {
                width,
                height,
                data,
                offset,
                density,
                alignment,
                bytes_per_line,
                print_area_width,
            } => {
                render_raster_image(
                    ui,
                    *width,
                    *height,
                    data,
                    *offset,
                    *density,
                    alignment,
                    printer_width_px,
                    *bytes_per_line,
                    *print_area_width,
                );
            }
            ReceiptElement::QrCode {
                data,
                size,
                alignment,
                offset,
                print_area_width,
            } => {
                render_qr_code(
                    ui,
                    data,
                    *size,
                    alignment,
                    *offset,
                    *print_area_width,
                    printer_width_px,
                );
            }
            ReceiptElement::PaperCut { cut_type } => {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("✂");
                    ui.strong(format!("PAPER CUT: {}", cut_type));
                });
                ui.separator();
            }
            ReceiptElement::CashDrawer {
                pin,
                on_time,
                off_time,
            } => {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label("💰");
                    ui.strong("CASH DRAWER OPEN");
                });
                ui.label(format!(
                    "Pin: {}  On: {}ms  Off: {}ms",
                    pin,
                    *on_time as u32 * 2,
                    *off_time as u32 * 2
                ));
                ui.separator();
            }
            ReceiptElement::Separator => {
                ui.add_space(4.0);
            }
            ReceiptElement::FormFeed => {
                // Don't add artificial spacing - only show protocol breaks
            }
        }
    }
}

// ============================================================================
// Screenshot / PNG export
// ----------------------------------------------------------------------------
// The receipt is drawn entirely with egui primitives (see paint_receipt_contents).
// To export the WHOLE receipt — including parts scrolled out of view — we render
// it once more off-screen, read the pixels back and encode a PNG. This is
// resolution-independent and pixel-identical to the on-screen preview.
//
// The receipt is rendered in horizontal TILES, one per frame, rather than into a
// single full-height framebuffer. Two reasons:
//
//   * A framebuffer taller than GL_MAX_TEXTURE_SIZE cannot be allocated at all.
//     A receipt is ~23 pt per line, so a single-texture capture died with
//     "framebuffer incomplete" past roughly 700 lines — exactly the long receipts
//     people most want to export.
//   * Doing the whole capture inside one `update()` froze the window for as long
//     as it took, with no progress shown and no way to tell it had even started.
//
// Each finished tile is streamed to a worker thread that appends its rows to the
// PNG, so peak memory is one tile rather than the whole receipt, and the UI
// thread only ever does one tile's worth of GL work per frame.
//
// Tiles are cut on exact device-pixel boundaries and the scene is translated by a
// whole number of device pixels. At an integer scale the result is bit-for-bit the
// same image whatever the tile height; at a fractional scale (only reached when the
// pixel budget forces one) f32 rounding in the translation shifts glyph antialiasing
// by well under a pixel — measured at most 4/255 on edge pixels, spread over every
// text row rather than concentrated at the tile joins. No seams either way.
// ============================================================================

/// Device-pixel height of one render tile. Small enough to keep a frame's GL work
/// short and bound the off-screen texture, large enough that long receipts don't
/// take many frames.
const TILE_H_PX: u32 = 2048;

/// Upper bound on total exported pixels. Past this the scale is reduced (never
/// below 1x, which is the receipt's true size and must always be exportable).
const MAX_TOTAL_PX: f64 = 300e6;

/// How long a receipt must stop growing before `ESCPRESSO_AUTOSHOT` captures it.
///
/// A receipt is parsed and appended one TCP read at a time, so the moment
/// `elements` becomes non-empty it is usually still streaming in. Capturing then
/// saves whatever arrived in the first few kilobytes. Waiting for a quiet spell
/// also covers a POS that holds the connection open after printing, which a
/// close-of-socket signal would not.
const AUTOSHOT_QUIET: std::time::Duration = std::time::Duration::from_millis(400);

/// What the autoshot hook should do this frame, given how long the receipt has
/// been idle (`None` = nothing has arrived yet).
#[derive(Debug, PartialEq, Eq)]
enum AutoshotStep {
    /// No receipt yet — nothing to schedule.
    Wait,
    /// Still streaming in; look again after this long.
    CheckAgainIn(std::time::Duration),
    /// The receipt has settled: capture it.
    Fire,
}

fn autoshot_step(idle: Option<std::time::Duration>) -> AutoshotStep {
    match idle {
        None => AutoshotStep::Wait,
        Some(idle) if idle >= AUTOSHOT_QUIET => AutoshotStep::Fire,
        Some(idle) => AutoshotStep::CheckAgainIn(AUTOSHOT_QUIET - idle),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NamingPreset {
    Timestamp,
    Sequence,
    Custom,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ShotRange {
    Full,
    Visible,
}

/// User-configurable screenshot settings. Persisted to a small config file when
/// `remember` is enabled.
struct ScreenshotSettings {
    dir: PathBuf,
    preset: NamingPreset,
    custom_template: String,
    range: ShotRange,
    scale: u32,
    open_after: bool,
    remember: bool,
}

impl Default for ScreenshotSettings {
    fn default() -> Self {
        Self {
            dir: default_screenshot_dir(),
            preset: NamingPreset::Timestamp,
            custom_template: "{name}-{date}-{seq}".to_string(),
            range: ShotRange::Full,
            scale: 2,
            open_after: true,
            remember: true,
        }
    }
}

impl ScreenshotSettings {
    /// The filename template currently in effect for the selected preset.
    fn effective_template(&self) -> String {
        match self.preset {
            NamingPreset::Timestamp => "{name}-{date}-{time}".to_string(),
            NamingPreset::Sequence => "{name}-{seq}".to_string(),
            NamingPreset::Custom => self.custom_template.clone(),
        }
    }

    fn config_path() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        Some(
            PathBuf::from(home)
                .join("Library")
                .join("Application Support")
                .join("escpresso")
                .join("screenshot.conf"),
        )
    }

    fn load() -> Self {
        let mut s = Self::default();
        let Some(path) = Self::config_path() else {
            return s;
        };
        let Ok(text) = std::fs::read_to_string(&path) else {
            return s;
        };
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            let (k, v) = (k.trim(), v.trim());
            match k {
                "dir" if !v.is_empty() => s.dir = PathBuf::from(v),
                "preset" => {
                    s.preset = match v {
                        "sequence" => NamingPreset::Sequence,
                        "custom" => NamingPreset::Custom,
                        _ => NamingPreset::Timestamp,
                    }
                }
                "template" => s.custom_template = v.to_string(),
                "range" => {
                    s.range = if v == "visible" {
                        ShotRange::Visible
                    } else {
                        ShotRange::Full
                    }
                }
                "scale" => s.scale = v.parse().unwrap_or(2).clamp(1, 4),
                "open_after" => s.open_after = v == "true",
                "remember" => s.remember = v == "true",
                _ => {}
            }
        }
        s
    }

    fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let preset = match self.preset {
            NamingPreset::Timestamp => "timestamp",
            NamingPreset::Sequence => "sequence",
            NamingPreset::Custom => "custom",
        };
        let range = match self.range {
            ShotRange::Full => "full",
            ShotRange::Visible => "visible",
        };
        let text = format!(
            "dir={}\npreset={}\ntemplate={}\nrange={}\nscale={}\nopen_after={}\nremember={}\n",
            self.dir.display(),
            preset,
            self.custom_template,
            range,
            self.scale,
            self.open_after,
            self.remember,
        );
        let _ = std::fs::write(&path, text);
    }
}

/// Default screenshot folder: ~/Desktop/escpresso/receipts.
fn default_screenshot_dir() -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join("Desktop").join("escpresso").join("receipts")
}

/// Replace the user's home prefix with `~` for a compact display path.
fn shorten_path(p: &Path) -> String {
    let s = p.display().to_string();
    if let Some(home) = std::env::var_os("HOME") {
        let home = home.to_string_lossy().to_string();
        if let Some(rest) = s.strip_prefix(&home) {
            return format!("~{rest}");
        }
    }
    s
}

/// The token values available to filename templates at a given instant.
struct NameVars {
    name: String,
    date: String,
    time: String,
    paper: String,
}

impl NameVars {
    fn now(paper: PaperSize) -> Self {
        let now = chrono::Local::now();
        Self {
            name: "receipt".to_string(),
            date: now.format("%Y%m%d").to_string(),
            time: now.format("%H%M%S").to_string(),
            paper: paper.label().to_string(),
        }
    }
}

/// Replace path-unsafe characters with `-`.
fn sanitize_filename(s: &str) -> String {
    s.chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '-'
            } else {
                c
            }
        })
        .collect()
}

/// Expand a filename template. `{seq}` becomes a zero-padded 4-digit number.
fn render_template(tpl: &str, vars: &NameVars, seq: u32) -> String {
    let out = tpl
        .replace("{name}", &vars.name)
        .replace("{date}", &vars.date)
        .replace("{time}", &vars.time)
        .replace("{paper}", &vars.paper)
        .replace("{seq}", &format!("{seq:04}"));
    let out = sanitize_filename(out.trim());
    if out.is_empty() {
        "receipt".to_string()
    } else {
        out
    }
}

/// Expand all tokens except `{seq}` (used to derive a scan prefix/suffix).
fn render_no_seq(part: &str, vars: &NameVars) -> String {
    sanitize_filename(
        &part
            .replace("{name}", &vars.name)
            .replace("{date}", &vars.date)
            .replace("{time}", &vars.time)
            .replace("{paper}", &vars.paper),
    )
}

/// A template guarantees unique filenames only if it varies per save.
fn template_has_unique_token(tpl: &str) -> bool {
    tpl.contains("{seq}") || tpl.contains("{time}")
}

/// Next sequence number for a `{seq}` template, by scanning existing files in
/// `dir` whose names match the template's fixed prefix/suffix. Returns 1 when the
/// template has no `{seq}` token or nothing matches.
fn next_sequence(dir: &Path, tpl: &str, vars: &NameVars) -> u32 {
    let Some(pos) = tpl.find("{seq}") else {
        return 1;
    };
    let prefix = render_no_seq(&tpl[..pos], vars);
    let suffix = format!("{}.png", render_no_seq(&tpl[pos + 5..], vars));
    let mut max = 0u32;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            let Some(mid) = name
                .strip_prefix(&prefix)
                .and_then(|m| m.strip_suffix(&suffix))
            else {
                continue;
            };
            if !mid.is_empty() && mid.bytes().all(|b| b.is_ascii_digit()) {
                if let Ok(n) = mid.parse::<u32>() {
                    max = max.max(n);
                }
            }
        }
    }
    max + 1
}

/// If `path` exists, append `-2`, `-3`, … until a free name is found.
fn dedup_path(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "png".to_string());
    for n in 2..100_000 {
        let cand = dir.join(format!("{stem}-{n}.{ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    path
}

/// A chunk of finished RGBA rows (top-down) on its way to the encoder thread.
enum TileMsg {
    Rows(Vec<u8>),
    Finish,
}

/// Spawn the PNG encoder. It owns the file for the whole capture: rows arrive over
/// `tx` as tiles finish, and the single result lands on the returned receiver.
///
/// The encoder writes to `<path>.part` and renames only on success, so a crash,
/// a quit mid-capture, or a full disk can never leave a truncated `.png` behind.
/// Dropping `tx` (i.e. dropping the job) aborts the capture and removes the part
/// file.
fn spawn_png_encoder(
    path: PathBuf,
    w: u32,
    h: u32,
) -> (
    std::sync::mpsc::SyncSender<TileMsg>,
    std::sync::mpsc::Receiver<Result<(), String>>,
) {
    // Bounded: if the encoder falls behind, the UI thread waits rather than
    // queueing unbounded tiles in RAM.
    let (tx, rx) = std::sync::mpsc::sync_channel::<TileMsg>(2);
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let part = path.with_extension("png.part");
        let result = encode_png_stream(&part, w, h, &rx).and_then(|()| {
            std::fs::rename(&part, &path)?;
            Ok(())
        });
        if result.is_err() {
            let _ = std::fs::remove_file(&part);
        }
        let _ = done_tx.send(result.map_err(|e| e.to_string()));
    });
    (tx, done_rx)
}

/// Stream `w`x`h` RGBA rows from `rx` straight into a PNG, never holding more than
/// one tile in memory. Errors if the sender hangs up before all rows arrive.
fn encode_png_stream(
    path: &Path,
    w: u32,
    h: u32,
    rx: &std::sync::mpsc::Receiver<TileMsg>,
) -> Result<()> {
    use std::io::Write as _;

    let file = std::fs::File::create(path)?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;

    let expected = w as u64 * h as u64 * 4;
    let mut written = 0u64;
    {
        let mut stream = writer.stream_writer()?;
        loop {
            match rx.recv() {
                Ok(TileMsg::Rows(bytes)) => {
                    written += bytes.len() as u64;
                    stream.write_all(&bytes)?;
                }
                Ok(TileMsg::Finish) => break,
                // Sender dropped: the capture was abandoned (window closed, etc).
                Err(_) => anyhow::bail!("capture cancelled"),
            }
        }
        if written != expected {
            anyhow::bail!("capture truncated ({written} of {expected} bytes)");
        }
        stream.finish()?;
    }
    writer.finish()?;
    Ok(())
}

/// Shift tessellated primitives up by `dy` points so the wanted band lands at the
/// top of the tile framebuffer.
///
/// Vertex positions are in points and the vertex shader maps them to device pixels
/// by multiplying by `pixels_per_point`. Callers pass a `dy` worth a whole number
/// of device pixels, so every glyph lands on the same subpixel offset it would
/// have had in a single full-height render — no seams, no doubled antialiasing.
fn translate_primitives(src: &[egui::ClippedPrimitive], dy: f32) -> Vec<egui::ClippedPrimitive> {
    src.iter()
        .map(|cp| {
            let mut cp = cp.clone();
            cp.clip_rect.min.y -= dy;
            cp.clip_rect.max.y -= dy;
            if let egui::epaint::Primitive::Mesh(mesh) = &mut cp.primitive {
                for v in &mut mesh.vertices {
                    v.pos.y -= dy;
                }
            }
            cp
        })
        .collect()
}

/// The pixel scale to render at: the user's setting, reduced only as far as needed
/// to respect the GL texture width limit and the total-pixel budget. Never below
/// 1x — a receipt must always be exportable at its true size.
fn capture_scale(scale: u32, width_pt: f32, height_pt: f32, max_side: u32) -> f32 {
    let mut ppp = scale.clamp(1, 4) as f32;
    if width_pt * ppp > max_side as f32 {
        ppp = max_side as f32 / width_pt;
    }
    let total_at_1x = (width_pt as f64) * (height_pt as f64);
    if total_at_1x * (ppp as f64).powi(2) > MAX_TOTAL_PX {
        ppp = (MAX_TOTAL_PX / total_at_1x).sqrt() as f32;
    }
    ppp.max(1.0)
}

/// The device-pixel row range to export, given the range setting and the live
/// ScrollArea metrics. Rows are relative to the top of the full receipt.
fn capture_rows(
    range: ShotRange,
    content_h: f32,
    scroll_y: f32,
    view_h: f32,
    ppp: f32,
) -> (u32, u32) {
    let (top_pt, bot_pt) = match range {
        ShotRange::Full => (0.0, content_h),
        ShotRange::Visible => (scroll_y.max(0.0), (scroll_y + view_h).min(content_h)),
    };
    let y0 = (top_pt * ppp).floor().max(0.0) as u32;
    let y1 = (bot_pt * ppp).ceil().max(0.0) as u32;
    (y0, y1.max(y0 + 1))
}

/// Flip `buf` vertically. GL reads a framebuffer bottom-up; PNG stores rows
/// top-down.
fn flip_rows(buf: &[u8], stride: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(buf.len());
    for row in buf.chunks_exact(stride).rev() {
        out.extend_from_slice(row);
    }
    out
}

/// Render one horizontal band of the receipt off-screen and read it back as
/// top-down RGBA rows.
///
/// The whole scene is painted every tile — the GL viewport and scissor clip it to
/// the band — so no element can be lost at a tile boundary.
fn render_capture_tile(
    gl: &Arc<eframe::glow::Context>,
    painter: &mut egui_glow::Painter,
    job: &CaptureJob,
    tile_h: u32,
) -> Result<Vec<u8>, String> {
    use eframe::glow::{self, HasContext as _};

    let y_px = job.y0_px + job.done_px;
    let first = job.done_px == 0;
    let last = job.done_px + tile_h >= job.h_px;

    // A whole number of device pixels, so glyphs land on the same subpixel offsets
    // they would have had in a single full-height render.
    let prims = translate_primitives(&job.prims, y_px as f32 / job.ppp);

    unsafe {
        let fbo = gl
            .create_framebuffer()
            .map_err(|e| format!("framebuffer: {e}"))?;
        let tex = match gl.create_texture() {
            Ok(t) => t,
            Err(e) => {
                gl.delete_framebuffer(fbo);
                return Err(format!("texture: {e}"));
            }
        };

        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
        gl.tex_image_2d(
            glow::TEXTURE_2D,
            0,
            glow::RGBA8 as i32,
            job.w_px as i32,
            tile_h as i32,
            0,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            None,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MIN_FILTER,
            glow::NEAREST as i32,
        );
        gl.tex_parameter_i32(
            glow::TEXTURE_2D,
            glow::TEXTURE_MAG_FILTER,
            glow::NEAREST as i32,
        );
        gl.bind_framebuffer(glow::FRAMEBUFFER, Some(fbo));
        gl.framebuffer_texture_2d(
            glow::FRAMEBUFFER,
            glow::COLOR_ATTACHMENT0,
            glow::TEXTURE_2D,
            Some(tex),
            0,
        );

        let status = gl.check_framebuffer_status(glow::FRAMEBUFFER);
        if status != glow::FRAMEBUFFER_COMPLETE {
            gl.bind_framebuffer(glow::FRAMEBUFFER, None);
            gl.delete_framebuffer(fbo);
            gl.delete_texture(tex);
            return Err(format!("off-screen framebuffer incomplete (0x{status:X})"));
        }

        gl.disable(glow::SCISSOR_TEST);
        gl.clear_color(1.0, 1.0, 1.0, 1.0);
        gl.clear(glow::COLOR_BUFFER_BIT);

        // The font atlas is uploaded with the first tile and freed after the last;
        // the tiles in between reuse it.
        if first {
            for (id, delta) in &job.textures.set {
                painter.set_texture(*id, delta);
            }
        }
        painter.paint_primitives([job.w_px, tile_h], job.ppp, &prims);
        if last {
            for &id in &job.textures.free {
                painter.free_texture(id);
            }
        }

        let mut buf = vec![0u8; (job.w_px as usize) * (tile_h as usize) * 4];
        gl.read_pixels(
            0,
            0,
            job.w_px as i32,
            tile_h as i32,
            glow::RGBA,
            glow::UNSIGNED_BYTE,
            glow::PixelPackData::Slice(&mut buf),
        );

        gl.bind_framebuffer(glow::FRAMEBUFFER, None);
        gl.delete_framebuffer(fbo);
        gl.delete_texture(tex);

        Ok(flip_rows(&buf, job.w_px as usize * 4))
    }
}

/// A capture in flight: the receipt is laid out and tessellated once, then painted
/// one tile per frame while a worker thread encodes the PNG behind it.
struct CaptureJob {
    /// Full-scene primitives, in points. Re-translated for each tile.
    prims: Vec<egui::ClippedPrimitive>,
    /// Font atlas deltas: uploaded with the first tile, freed after the last.
    textures: egui::TexturesDelta,
    ppp: f32,
    w_px: u32,
    /// Device-pixel row (from the top of the full receipt) where the export starts.
    y0_px: u32,
    /// Height of the exported band in device pixels.
    h_px: u32,
    /// Rows rendered and handed to the encoder so far.
    done_px: u32,
    tx: std::sync::mpsc::SyncSender<TileMsg>,
    result: std::sync::mpsc::Receiver<Result<(), String>>,
    path: PathBuf,
    /// A rendered tile the encoder wasn't ready for. Held here and retried next
    /// frame rather than blocking the UI thread on the channel.
    pending_rows: Option<Vec<u8>>,
    /// Every tile has been sent; only the encoder is still working.
    flushed: bool,
}

impl CaptureJob {
    fn progress(&self) -> f32 {
        (self.done_px as f32 / self.h_px as f32).clamp(0.0, 1.0)
    }
}

/// Outcome of the most recent capture. One value, so a stale success can never
/// hide a fresh failure.
enum ShotStatus {
    Saved(String),
    Failed(String),
}

impl VirtualEscPosApp {
    /// Lay out and tessellate the receipt, reserve the output filename, and start
    /// the encoder thread. The tiles themselves are rendered by `drive_capture`.
    ///
    /// On any failure here nothing is started and `shot_status` explains why.
    fn begin_capture(&mut self) {
        let paper = *self.state.paper_size.lock().unwrap();
        let elements = self.state.elements.lock().unwrap().clone();
        if elements.is_empty() {
            self.shot_status = Some(ShotStatus::Failed(
                "Receipt is empty — nothing to capture".to_string(),
            ));
            return;
        }
        let Some(gl) = self.gl.clone() else {
            self.shot_status = Some(ShotStatus::Failed("No GL context".to_string()));
            return;
        };

        // Created once and reused. It also reports the real GL_MAX_TEXTURE_SIZE,
        // which is what bounds a tile — no hard-coded guess.
        if self.shot_painter.is_none() {
            match egui_glow::Painter::new(gl.clone(), "", None, false) {
                Ok(p) => self.shot_painter = Some(p),
                Err(e) => {
                    self.shot_status = Some(ShotStatus::Failed(format!("GL init failed: {e}")));
                    return;
                }
            }
        }
        let max_side = self.shot_painter.as_ref().unwrap().max_texture_side() as u32;
        if TILE_H_PX > max_side {
            self.shot_status = Some(ShotStatus::Failed(format!(
                "GL texture limit too small ({max_side}px)"
            )));
            return;
        }

        let width_pt = paper.width_px();
        let height_pt = self.last_content_h.max(1.0);
        let ppp = capture_scale(self.shot.scale, width_pt, height_pt, max_side);

        // Lay the receipt out once at full height so every tile shares identical
        // text wrapping and element positions.
        let octx = self
            .offscreen
            .get_or_insert_with(egui::Context::default)
            .clone();
        octx.set_visuals(egui::Visuals::light());

        // The scale is declared through RawInput, NOT Context::set_pixels_per_point.
        // The latter defers a zoom change to the next pass, and that pass then
        // *overwrites* `screen_rect` with the previous one rescaled (egui's
        // ContextImpl::begin_pass, "a bit hacky, but required to avoid jitter").
        // On a fresh context the previous rect is egui's 10000x10000 default, so
        // the receipt got laid out into a 10000/ppp-point panel and everything
        // below that was clipped away — a 2x capture silently lost every line past
        // ~216. Setting native_pixels_per_point leaves zoom_factor at 1 and keeps
        // the screen_rect we asked for.
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(width_pt, height_pt),
            )),
            max_texture_side: Some(max_side as usize),
            ..Default::default()
        };
        raw.viewports
            .entry(raw.viewport_id)
            .or_default()
            .native_pixels_per_point = Some(ppp);

        let full = octx.run(raw, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::none().fill(egui::Color32::WHITE))
                .show(ctx, |ui| {
                    ui.set_width(width_pt);
                    paint_receipt_contents(ui, &elements, paper);
                });
        });
        let ppp = octx.pixels_per_point();
        let prims = octx.tessellate(full.shapes, ppp);

        let w_px = ((width_pt * ppp).round() as u32).max(1);
        let full_h_px = ((height_pt * ppp).round() as u32).max(1);
        let (y0, y1) = capture_rows(
            self.shot.range,
            height_pt,
            self.last_scroll_y,
            self.last_view_h,
            ppp,
        );
        let y0_px = y0.min(full_h_px - 1);
        let h_px = y1.min(full_h_px).saturating_sub(y0_px).max(1);

        let dir = self.shot.dir.clone();
        if let Err(e) = std::fs::create_dir_all(&dir) {
            self.shot_status = Some(ShotStatus::Failed(format!("Cannot create folder: {e}")));
            return;
        }
        let vars = NameVars::now(paper);
        let tpl = self.shot.effective_template();
        let seq = next_sequence(&dir, &tpl, &vars);
        let name = format!("{}.png", render_template(&tpl, &vars, seq));
        let path = dedup_path(dir.join(name));

        let (tx, result) = spawn_png_encoder(path.clone(), w_px, h_px);
        self.shot_status = None;
        self.capture = Some(CaptureJob {
            prims,
            textures: full.textures_delta,
            ppp,
            w_px,
            y0_px,
            h_px,
            done_px: 0,
            tx,
            result,
            path,
            pending_rows: None,
            flushed: false,
        });
    }

    /// Advance an in-flight capture by exactly one tile, then poll the encoder.
    /// Keeps the frame's GL work bounded no matter how long the receipt is.
    fn drive_capture(&mut self, ctx: &egui::Context) {
        if self.capture.is_none() {
            return;
        }

        let mut outcome: Option<Result<(), String>> = None;
        {
            // Disjoint field borrows: the job, the painter and the GL context.
            let job = self.capture.as_mut().unwrap();

            use std::sync::mpsc::TrySendError;

            // Hand over a tile the encoder wasn't ready for last frame. Nothing here
            // ever blocks: if the encoder is behind, the renderer simply waits a
            // frame. A slow disk paces the capture rather than freezing the window.
            if let Some(rows) = job.pending_rows.take() {
                match job.tx.try_send(TileMsg::Rows(rows)) {
                    Ok(()) => {}
                    Err(TrySendError::Full(TileMsg::Rows(rows))) => job.pending_rows = Some(rows),
                    Err(_) => outcome = Some(Err("encoder stopped".to_string())),
                }
            }

            // At most one tile is rendered ahead of the encoder.
            if outcome.is_none() && job.pending_rows.is_none() && job.done_px < job.h_px {
                let tile_h = TILE_H_PX.min(job.h_px - job.done_px);
                match (self.gl.as_ref(), self.shot_painter.as_mut()) {
                    (Some(gl), Some(painter)) => {
                        match render_capture_tile(gl, painter, job, tile_h) {
                            Ok(rows) => {
                                job.done_px += tile_h;
                                match job.tx.try_send(TileMsg::Rows(rows)) {
                                    Ok(()) => {}
                                    Err(TrySendError::Full(TileMsg::Rows(rows))) => {
                                        job.pending_rows = Some(rows)
                                    }
                                    Err(_) => outcome = Some(Err("encoder stopped".to_string())),
                                }
                            }
                            Err(e) => outcome = Some(Err(e)),
                        }
                    }
                    _ => outcome = Some(Err("GL context lost".to_string())),
                }
            }

            if outcome.is_none()
                && job.pending_rows.is_none()
                && job.done_px >= job.h_px
                && !job.flushed
            {
                match job.tx.try_send(TileMsg::Finish) {
                    Ok(()) => job.flushed = true,
                    Err(TrySendError::Full(_)) => {} // retry next frame
                    Err(TrySendError::Disconnected(_)) => {
                        outcome = Some(Err("encoder stopped".to_string()))
                    }
                }
            }

            if outcome.is_none() && job.flushed {
                use std::sync::mpsc::TryRecvError;
                match job.result.try_recv() {
                    Ok(r) => outcome = Some(r),
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => {
                        outcome = Some(Err("encoder died".to_string()))
                    }
                }
            }
        }

        let Some(result) = outcome else {
            // Still working — keep frames coming so the progress bar animates.
            ctx.request_repaint();
            return;
        };

        // Dropping the job drops its sender, which tells a still-running encoder to
        // abandon the capture and delete its part file.
        let job = self.capture.take().unwrap();
        self.shot_status = Some(match result {
            Ok(()) => {
                let fname = job
                    .path
                    .file_name()
                    .map(|s| s.to_string_lossy().to_string())
                    .unwrap_or_default();
                println!("Saved screenshot: {}", job.path.display());
                if self.shot.remember {
                    self.shot.save();
                }
                if self.shot.open_after {
                    let _ = std::process::Command::new("open")
                        .arg(&self.shot.dir)
                        .spawn();
                }
                ShotStatus::Saved(fname)
            }
            Err(e) => ShotStatus::Failed(format!("Save failed: {e}")),
        });
        ctx.request_repaint();
    }

    /// Popover body for "New printer": pick an IP and open another window on it.
    fn new_printer_ui(&mut self, ui: &mut egui::Ui) {
        let gray = egui::Color32::from_gray(120);
        let pending = self.new_printer_pending.is_some();

        // Header with close button.
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("New printer").strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new("\u{00D7}").color(gray).size(18.0))
                            .frame(false),
                    )
                    .on_hover_text("Close")
                    .clicked()
                {
                    self.show_new_printer = false;
                }
            });
        });
        ui.add_space(6.0);
        ui.label(
            egui::RichText::new("Opens another simulator window on a new IP, same port 9100.")
                .small()
                .color(gray),
        );
        ui.add_space(10.0);

        // IP field — auto-filled by a background scan; a ↻ button re-scans, and
        // the field stays editable for a manual override.
        let scanning = self.new_printer_scan.is_some();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("NEW IP ADDRESS").small().color(gray));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add_enabled(
                        !scanning && !pending,
                        egui::Button::new("\u{21BB}").frame(false),
                    )
                    .on_hover_text("Find another free IP")
                    .clicked()
                {
                    self.start_ip_scan();
                }
            });
        });
        ui.add_space(3.0);
        ui.add_enabled(
            !pending && !scanning,
            egui::TextEdit::singleline(&mut self.new_printer_ip)
                .desired_width(f32::INFINITY)
                .font(egui::TextStyle::Monospace),
        );
        if scanning {
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(12.0));
                ui.label(
                    egui::RichText::new("Finding a free IP on your network…")
                        .small()
                        .color(gray),
                );
            });
        } else if let Some(iface) = &self.new_printer_iface {
            ui.add_space(3.0);
            ui.label(
                egui::RichText::new(format!("added to {} as a /32 alias", iface))
                    .small()
                    .color(gray),
            );
        }
        ui.add_space(12.0);

        // Action: spinner while the admin prompt/spawn runs, else the button.
        let valid = self
            .new_printer_ip
            .trim()
            .parse::<std::net::Ipv4Addr>()
            .is_ok();
        if pending {
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new());
                ui.label(
                    egui::RichText::new("Waiting for your password…")
                        .small()
                        .color(gray),
                );
            });
        } else if ui
            .add_enabled(
                valid && !scanning,
                egui::Button::new("Add IP & open window"),
            )
            .clicked()
        {
            self.start_new_printer();
        }

        // Last result.
        if let Some((ok, msg)) = &self.new_printer_status {
            ui.add_space(8.0);
            let color = if *ok {
                egui::Color32::from_rgb(0x1f, 0x7d, 0x45)
            } else {
                egui::Color32::from_rgb(0xb0, 0x3a, 0x2e)
            };
            ui.label(egui::RichText::new(msg).small().color(color));
        }
        ui.add_space(8.0);
        ui.label(
            egui::RichText::new(
                "Asks for your Mac password to add the address \
                 (temporary — it resets on restart).",
            )
            .small()
            .color(egui::Color32::from_gray(150)),
        );
    }

    /// Kick off a background scan for a free LAN IP; the result is polled in
    /// `update` and auto-filled into the field. Non-blocking so the UI stays live.
    fn start_ip_scan(&mut self) {
        let base = match detect_lan_ip() {
            Some(ip) => ip,
            None => return,
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let state = self.state.clone();
        self.new_printer_scan = Some(rx);
        std::thread::spawn(move || {
            let _ = tx.send(find_free_ip(&base));
            state.request_repaint();
        });
    }

    /// Kick off the add-alias + spawn worker on a background thread so the
    /// admin password dialog doesn't freeze the UI. Result is polled in `update`.
    fn start_new_printer(&mut self) {
        let ip = self.new_printer_ip.trim().to_string();
        let iface = self
            .new_printer_iface
            .clone()
            .unwrap_or_else(|| "en0".to_string());
        let already_present = local_ipv4_addrs().iter().any(|a| a == &ip);
        // Only let the child remove the alias on close if WE added it here —
        // never clean up a pre-existing address the user/IT configured.
        let owns_alias = !already_present;
        let (tx, rx) = std::sync::mpsc::channel();
        let state = self.state.clone();
        self.new_printer_pending = Some(rx);
        self.new_printer_status = None;
        std::thread::spawn(move || {
            let result = (|| -> Result<String, String> {
                if !already_present {
                    add_ip_alias(&iface, &ip)?;
                }
                spawn_another_instance(&format!("{}:9100", ip), owns_alias)?;
                Ok(format!("Opened a printer at {}:9100", ip))
            })();
            let _ = tx.send(result);
            state.request_repaint();
        });
    }

    fn screenshot_settings_ui(&mut self, ui: &mut egui::Ui) {
        let gray = egui::Color32::from_gray(120);

        // Header with close button.
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new("Screenshot").strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .add(
                        egui::Button::new(egui::RichText::new("\u{00D7}").color(gray).size(18.0))
                            .frame(false),
                    )
                    .on_hover_text("Close")
                    .clicked()
                {
                    self.show_shot_settings = false;
                }
            });
        });
        ui.add_space(8.0);

        // Save location.
        ui.label(egui::RichText::new("SAVE LOCATION").small().color(gray));
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            if ui.button("Browse...").clicked() {
                if let Some(d) = rfd::FileDialog::new()
                    .set_directory(&self.shot.dir)
                    .pick_folder()
                {
                    self.shot.dir = d;
                }
            }
            ui.label(
                egui::RichText::new(shorten_path(&self.shot.dir))
                    .monospace()
                    .small(),
            );
        });
        ui.add_space(12.0);

        // Filename preset + optional custom template.
        ui.label(egui::RichText::new("FILENAME").small().color(gray));
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if shot_seg(ui, "Timestamp", self.shot.preset == NamingPreset::Timestamp).clicked() {
                self.shot.preset = NamingPreset::Timestamp;
            }
            if shot_seg(ui, "Prefix + #", self.shot.preset == NamingPreset::Sequence).clicked() {
                self.shot.preset = NamingPreset::Sequence;
            }
            if shot_seg(ui, "Custom", self.shot.preset == NamingPreset::Custom).clicked() {
                self.shot.preset = NamingPreset::Custom;
            }
        });
        if self.shot.preset == NamingPreset::Custom {
            ui.add_space(6.0);
            ui.add(
                egui::TextEdit::singleline(&mut self.shot.custom_template)
                    .desired_width(f32::INFINITY)
                    .font(egui::TextStyle::Monospace),
            );
            ui.add_space(5.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = egui::vec2(5.0, 5.0);
                for tok in ["{name}", "{date}", "{time}", "{seq}", "{paper}"] {
                    if shot_chip(ui, tok).clicked() {
                        self.shot.custom_template.push_str(tok);
                    }
                }
            });
        }
        ui.add_space(10.0);

        // Live filename preview card (green = unique, amber = may collide).
        let paper = *self.state.paper_size.lock().unwrap();
        let vars = NameVars::now(paper);
        let tpl = self.shot.effective_template();
        let seq = next_sequence(&self.shot.dir, &tpl, &vars);
        let preview = format!("{}.png", render_template(&tpl, &vars, seq));
        let unique = template_has_unique_token(&tpl);
        let (fill, stroke) = if unique {
            (
                egui::Color32::from_rgb(0xf2, 0xf8, 0xf2),
                egui::Color32::from_rgb(0xd4, 0xe6, 0xd4),
            )
        } else {
            (
                egui::Color32::from_rgb(0xfd, 0xf5, 0xea),
                egui::Color32::from_rgb(0xf0, 0xdb, 0xbe),
            )
        };
        egui::Frame::none()
            .fill(fill)
            .stroke(egui::Stroke::new(1.0, stroke))
            .rounding(egui::Rounding::same(7.0))
            .inner_margin(egui::Margin::symmetric(10.0, 8.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new("Preview").small().color(gray));
                    ui.label(
                        egui::RichText::new(&preview)
                            .monospace()
                            .color(egui::Color32::from_rgb(0x1f, 0x7d, 0x45)),
                    );
                });
                if !unique {
                    ui.label(
                        egui::RichText::new(
                            "No {seq}/{time}: repeated saves get -2, -3... suffixes",
                        )
                        .small()
                        .color(egui::Color32::from_rgb(0xb8, 0x72, 0x2a)),
                    );
                }
            });
        ui.add_space(12.0);

        // Range & quality.
        ui.label(egui::RichText::new("RANGE & QUALITY").small().color(gray));
        ui.add_space(3.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 4.0;
            if shot_seg(ui, "Whole receipt", self.shot.range == ShotRange::Full).clicked() {
                self.shot.range = ShotRange::Full;
            }
            if shot_seg(ui, "Visible", self.shot.range == ShotRange::Visible).clicked() {
                self.shot.range = ShotRange::Visible;
            }
            ui.add_space(10.0);
            if shot_seg(ui, "1x", self.shot.scale == 1).clicked() {
                self.shot.scale = 1;
            }
            if shot_seg(ui, "2x", self.shot.scale == 2).clicked() {
                self.shot.scale = 2;
            }
        });
        ui.add_space(10.0);

        ui.checkbox(&mut self.shot.open_after, "Reveal in Finder after saving");
        ui.checkbox(&mut self.shot.remember, "Remember these settings");
        ui.add_space(10.0);
        ui.separator();
        ui.add_space(8.0);

        // Footer: capture button (or its progress bar) + the last outcome.
        ui.horizontal(|ui| {
            if let Some(job) = &self.capture {
                shot_progress_bar(ui, job.progress());
            } else {
                if shot_primary_button(ui, "Capture now").clicked() {
                    self.pending_capture = true;
                }
                shot_status_label(ui, self.shot_status.as_ref());
            }
        });
    }
}

#[cfg(test)]
mod screenshot_tests {
    use super::*;

    fn vars() -> NameVars {
        NameVars {
            name: "receipt".to_string(),
            date: "20260605".to_string(),
            time: "143022".to_string(),
            paper: "80mm".to_string(),
        }
    }

    #[test]
    fn template_expands_tokens() {
        let v = vars();
        assert_eq!(
            render_template("{name}-{date}-{time}", &v, 7),
            "receipt-20260605-143022"
        );
        assert_eq!(render_template("{name}-{seq}", &v, 7), "receipt-0007");
        assert_eq!(render_template("{paper}_{seq}", &v, 42), "80mm_0042");
    }

    #[test]
    fn template_sanitizes_and_falls_back() {
        let v = vars();
        // Path separators in tokens would be unsafe; ensure they are replaced.
        assert_eq!(render_template("a/b:c", &v, 1), "a-b-c");
        assert_eq!(render_template("   ", &v, 1), "receipt");
    }

    #[test]
    fn unique_token_detection() {
        assert!(template_has_unique_token("{name}-{seq}"));
        assert!(template_has_unique_token("{name}-{time}"));
        assert!(!template_has_unique_token("{name}-{date}"));
        assert!(!template_has_unique_token("receipt"));
    }

    #[test]
    fn next_sequence_scans_existing_files() {
        let dir = std::env::temp_dir().join(format!("escpresso_seq_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let v = vars();
        // Empty dir -> 1
        assert_eq!(next_sequence(&dir, "{name}-{seq}", &v), 1);
        // Existing receipt-0001.png and receipt-0005.png -> next is 6
        std::fs::write(dir.join("receipt-0001.png"), b"x").unwrap();
        std::fs::write(dir.join("receipt-0005.png"), b"x").unwrap();
        std::fs::write(dir.join("unrelated.png"), b"x").unwrap();
        assert_eq!(next_sequence(&dir, "{name}-{seq}", &v), 6);
        // No {seq} token -> always 1
        assert_eq!(next_sequence(&dir, "{name}-{date}", &v), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    const W80: f32 = 576.0; // 80mm print head, in points

    #[test]
    fn scale_is_honoured_when_it_fits() {
        assert_eq!(capture_scale(4, W80, 1000.0, 16384), 4.0);
        assert_eq!(capture_scale(1, W80, 1000.0, 16384), 1.0);
        // Out-of-range settings are clamped to the 1..4 the UI offers.
        assert_eq!(capture_scale(9, W80, 100.0, 16384), 4.0);
        assert_eq!(capture_scale(0, W80, 100.0, 16384), 1.0);
    }

    #[test]
    fn scale_never_drops_below_1x_for_a_very_long_receipt() {
        // A receipt ~23 pt per line; 5000 lines is far past any texture limit.
        // The old code clamped on max(width, height) and then `.max(1.0)`, which
        // silently produced a framebuffer taller than the GL limit -> capture died.
        // Tiling means height no longer bounds the scale, and 1x is always allowed.
        let tall = 5000.0 * 23.15;
        let ppp = capture_scale(4, W80, tall, 16384);
        assert!(ppp >= 1.0, "scale fell below 1x: {ppp}");
        // Still inside the total-pixel budget.
        let total = (W80 * ppp) as f64 * (tall * ppp) as f64;
        assert!(total <= MAX_TOTAL_PX * 1.01, "over pixel budget: {total}");
    }

    #[test]
    fn scale_backs_off_to_respect_the_pixel_budget() {
        // Long enough that 4x would blow the budget, short enough that 1x is fine.
        let tall = 3000.0 * 23.15;
        let ppp = capture_scale(4, W80, tall, 16384);
        assert!(
            ppp > 1.0 && ppp < 4.0,
            "expected a reduced scale, got {ppp}"
        );
    }

    #[test]
    fn scale_respects_a_small_texture_limit() {
        // A GPU reporting only 1024 px cannot hold a 576pt receipt at 2x.
        let ppp = capture_scale(4, W80, 500.0, 1024);
        assert!(W80 * ppp <= 1024.0, "width {} exceeds limit", W80 * ppp);
    }

    #[test]
    fn full_range_covers_the_whole_receipt() {
        let (y0, y1) = capture_rows(ShotRange::Full, 1000.0, 300.0, 400.0, 2.0);
        assert_eq!((y0, y1), (0, 2000));
    }

    #[test]
    fn visible_range_tracks_the_scroll_offset() {
        let (y0, y1) = capture_rows(ShotRange::Visible, 1000.0, 300.0, 400.0, 2.0);
        assert_eq!((y0, y1), (600, 1400));
    }

    #[test]
    fn visible_range_is_clamped_to_the_content() {
        // Scrolled to the bottom with a viewport taller than what remains.
        let (y0, y1) = capture_rows(ShotRange::Visible, 1000.0, 900.0, 400.0, 2.0);
        assert_eq!((y0, y1), (1800, 2000));
        // Degenerate: no content. Still a non-empty, orderly range.
        let (y0, y1) = capture_rows(ShotRange::Visible, 0.0, 0.0, 400.0, 1.0);
        assert!(y1 > y0);
    }

    #[test]
    fn tiles_cover_the_band_exactly_once() {
        // The loop `drive_capture` runs: tiles of TILE_H_PX until h_px is reached.
        for h_px in [1u32, 2047, 2048, 2049, 18430, 37_000] {
            let mut done = 0u32;
            let mut tiles = 0u32;
            while done < h_px {
                done += TILE_H_PX.min(h_px - done);
                tiles += 1;
                assert!(tiles < 10_000, "tiling did not terminate");
            }
            assert_eq!(done, h_px, "tiles must sum to exactly h_px");
        }
    }

    #[test]
    fn flip_rows_reverses_row_order_not_pixels() {
        // Two rows of one RGBA pixel each.
        let buf = [1u8, 2, 3, 4, 5, 6, 7, 8];
        assert_eq!(flip_rows(&buf, 4), vec![5, 6, 7, 8, 1, 2, 3, 4]);
    }

    /// The encoder's contract: it either writes every row or reports an error.
    /// The caller relies on that to keep a truncated capture out of the final file.
    fn run_encoder(
        w: u32,
        h: u32,
        feed: impl FnOnce(&std::sync::mpsc::SyncSender<TileMsg>),
    ) -> (Result<()>, PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "escpresso-enc-{w}x{h}-{:?}.png",
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        let (tx, rx) = std::sync::mpsc::sync_channel::<TileMsg>(8);
        feed(&tx);
        drop(tx);
        (encode_png_stream(&path, w, h, &rx), path)
    }

    #[test]
    fn encoder_writes_every_row_then_finishes() {
        let (w, h) = (4u32, 6u32);
        let (r, path) = run_encoder(w, h, |tx| {
            // Two tiles of 3 rows each, then Finish.
            for _ in 0..2 {
                tx.send(TileMsg::Rows(vec![0xAB; (w * 3 * 4) as usize]))
                    .unwrap();
            }
            tx.send(TileMsg::Finish).unwrap();
        });
        assert!(r.is_ok(), "expected success, got {r:?}");
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[1..4], b"PNG", "not a PNG");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn encoder_rejects_a_capture_that_stops_early() {
        // Finish arrives before all the rows: the image would be half-written.
        let (w, h) = (4u32, 6u32);
        let (r, path) = run_encoder(w, h, |tx| {
            tx.send(TileMsg::Rows(vec![0; (w * 3 * 4) as usize]))
                .unwrap();
            tx.send(TileMsg::Finish).unwrap();
        });
        assert!(r.is_err(), "truncated capture must not succeed");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn autoshot_waits_for_an_empty_receipt() {
        assert_eq!(autoshot_step(None), AutoshotStep::Wait);
    }

    #[test]
    fn autoshot_does_not_fire_on_a_receipt_still_streaming_in() {
        // The old hook fired the instant `elements` went non-empty, which for a
        // long receipt is after only the first TCP read — it captured a stub.
        let step = autoshot_step(Some(std::time::Duration::from_millis(1)));
        assert_eq!(
            step,
            AutoshotStep::CheckAgainIn(AUTOSHOT_QUIET - std::time::Duration::from_millis(1))
        );
    }

    #[test]
    fn autoshot_fires_once_the_receipt_goes_quiet() {
        assert_eq!(autoshot_step(Some(AUTOSHOT_QUIET)), AutoshotStep::Fire);
        assert_eq!(
            autoshot_step(Some(AUTOSHOT_QUIET + std::time::Duration::from_secs(5))),
            AutoshotStep::Fire
        );
    }

    #[test]
    fn autoshot_reschedules_only_for_the_time_left() {
        // Each frame the wait shrinks; it never asks for a longer delay than remains.
        for ms in [0u64, 100, 399] {
            let idle = std::time::Duration::from_millis(ms);
            match autoshot_step(Some(idle)) {
                AutoshotStep::CheckAgainIn(d) => {
                    assert_eq!(d, AUTOSHOT_QUIET - idle);
                    assert!(d <= AUTOSHOT_QUIET);
                }
                other => panic!("expected a reschedule at {ms}ms, got {other:?}"),
            }
        }
    }

    #[test]
    fn receipt_idle_tracks_arrivals_and_ignores_an_empty_receipt() {
        let state = AppState::new();
        // Nothing has arrived.
        assert!(state.receipt_idle_for().is_none());

        // A timestamp without any element must not look like a settled receipt,
        // or autoshot would capture nothing.
        state.note_element_arrival();
        assert!(state.receipt_idle_for().is_none());

        state
            .elements
            .lock()
            .unwrap()
            .push(ReceiptElement::Separator);
        state.note_element_arrival();
        let idle = state.receipt_idle_for().expect("receipt should be tracked");
        assert!(idle < AUTOSHOT_QUIET, "a fresh arrival must not look quiet");

        // Clearing forgets the receipt entirely.
        state.clear_receipt();
        assert!(state.receipt_idle_for().is_none());
    }

    #[test]
    fn encoder_rejects_an_abandoned_capture() {
        // Sender dropped mid-stream (window closed, capture cancelled).
        let (w, h) = (4u32, 6u32);
        let (r, path) = run_encoder(w, h, |tx| {
            tx.send(TileMsg::Rows(vec![0; (w * 4) as usize])).unwrap();
        });
        assert!(r.is_err(), "abandoned capture must not succeed");
        let _ = std::fs::remove_file(&path);
    }
}

#[cfg(test)]
mod bind_tests {
    use super::*;

    #[test]
    fn normalize_bind_falls_back_to_wildcard() {
        // The pure normalizer's empty case = the offline fallback. The real
        // no-flag default (parse_bind_addr) binds the detected LAN IP instead.
        assert_eq!(normalize_bind(None), "0.0.0.0:9100");
        assert_eq!(normalize_bind(Some(String::new())), "0.0.0.0:9100");
    }

    #[test]
    fn bare_ip_gets_default_port() {
        assert_eq!(
            normalize_bind(Some("192.168.1.51".into())),
            "192.168.1.51:9100"
        );
    }

    #[test]
    fn ip_with_port_is_preserved() {
        assert_eq!(
            normalize_bind(Some("192.168.1.51:9101".into())),
            "192.168.1.51:9101"
        );
    }

    #[test]
    fn colon_port_only_binds_wildcard() {
        assert_eq!(normalize_bind(Some(":9101".into())), "0.0.0.0:9101");
    }

    #[test]
    fn split_host_port_defaults_missing_port() {
        assert_eq!(
            split_host_port("192.168.1.51:9100"),
            ("192.168.1.51", "9100")
        );
        assert_eq!(split_host_port("192.168.1.51"), ("192.168.1.51", "9100"));
    }

    #[test]
    fn display_keeps_explicit_ip() {
        // An explicit IP is shown as-is (no LAN-IP substitution).
        assert_eq!(display_addr_for("192.168.1.51:9100"), "192.168.1.51:9100");
        assert_eq!(display_addr_for("192.168.1.51"), "192.168.1.51:9100");
    }

    #[test]
    fn hex_netmask_converts() {
        assert_eq!(
            hex_netmask_to_dotted("0xffffff00").as_deref(),
            Some("255.255.255.0")
        );
        assert_eq!(
            hex_netmask_to_dotted("0xffff0000").as_deref(),
            Some("255.255.0.0")
        );
        // Not a hex netmask (e.g. Linux dotted form) -> None, caller falls back.
        assert_eq!(hex_netmask_to_dotted("255.0.0.0"), None);
    }

    #[test]
    fn suggest_alias_ip_stays_on_subnet() {
        assert_eq!(suggest_alias_ip("192.168.0.104"), "192.168.0.150");
        // Avoid suggesting the host's own address when it is already .150.
        assert_eq!(suggest_alias_ip("192.168.0.150"), "192.168.0.151");
    }

    #[test]
    fn is_mac_recognizes_real_macs_only() {
        assert!(is_mac("a1:b2:c3:d4:e5:f6"));
        assert!(is_mac("0:1:2:3:4:5")); // arp prints single-digit groups
        assert!(!is_mac("(incomplete)"));
        assert!(!is_mac("192.168.0.150"));
        assert!(!is_mac("a1:b2:c3:d4:e5")); // only 5 groups
        assert!(!is_mac("zz:b2:c3:d4:e5:f6")); // non-hex
    }
}

/// A primary (filled, dark) button used in the screenshot UI.
fn shot_primary_button(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(label).color(egui::Color32::WHITE))
            .fill(egui::Color32::from_gray(24))
            .rounding(egui::Rounding::same(5.0)),
    )
}

/// Occupies the Save-PNG button's slot while a capture runs, so the control is
/// literally not there to be clicked a second time.
fn shot_progress_bar(ui: &mut egui::Ui, progress: f32) {
    ui.add(
        egui::ProgressBar::new(progress)
            .desired_width(96.0)
            .rounding(egui::Rounding::same(5.0))
            .fill(egui::Color32::from_gray(24))
            .text(
                egui::RichText::new(format!("Saving {:.0}%", progress * 100.0))
                    .small()
                    .color(egui::Color32::WHITE),
            ),
    );
}

/// The last capture's outcome: a green tick with the filename, or a red message.
/// Failures are never masked by an earlier success — there is only one status.
fn shot_status_label(ui: &mut egui::Ui, status: Option<&ShotStatus>) {
    match status {
        Some(ShotStatus::Saved(name)) => {
            ui.label(
                egui::RichText::new(format!("\u{2713} {name}"))
                    .small()
                    .color(egui::Color32::from_rgb(0x1f, 0x9d, 0x57)),
            );
        }
        Some(ShotStatus::Failed(msg)) => {
            ui.label(
                egui::RichText::new(format!("\u{2717} {msg}"))
                    .small()
                    .color(egui::Color32::from_rgb(0xc0, 0x39, 0x2b)),
            );
        }
        None => {}
    }
}

/// A small icon button. egui renders emoji glyphs (e.g. the gear) in their own
/// ink and ignores text color, so we keep a dark glyph on a light fill and show
/// the "active" state with a darker fill + border instead of inverting to black.
fn shot_icon_toggle(ui: &mut egui::Ui, label: &str, active: bool) -> egui::Response {
    let bg = if active {
        egui::Color32::from_gray(206)
    } else {
        egui::Color32::from_gray(238)
    };
    let stroke = if active {
        egui::Stroke::new(1.0, egui::Color32::from_gray(120))
    } else {
        egui::Stroke::NONE
    };
    ui.add(
        egui::Button::new(
            egui::RichText::new(label)
                .color(egui::Color32::from_gray(30))
                .size(15.0),
        )
        .fill(bg)
        .stroke(stroke)
        .rounding(egui::Rounding::same(5.0)),
    )
}

fn popover_outer_width(content_width: f32) -> f32 {
    content_width + POPOVER_FRAME_MARGIN * 2.0
}

fn popover_pos_below_left_aligned(
    trigger: egui::Rect,
    outer_width: f32,
    bounds: egui::Rect,
) -> egui::Pos2 {
    let x = clamp_popover_x(trigger.left(), outer_width, bounds);
    egui::pos2(x, trigger.bottom() + POPOVER_GAP)
}

fn popover_pos_below_right_aligned(
    trigger: egui::Rect,
    outer_width: f32,
    bounds: egui::Rect,
) -> egui::Pos2 {
    let x = clamp_popover_x(trigger.right() - outer_width, outer_width, bounds);
    egui::pos2(x, trigger.bottom() + POPOVER_GAP)
}

fn clamp_popover_x(x: f32, outer_width: f32, bounds: egui::Rect) -> f32 {
    let min_x = bounds.left() + POPOVER_EDGE_MARGIN;
    let max_x = (bounds.right() - outer_width - POPOVER_EDGE_MARGIN).max(min_x);
    x.clamp(min_x, max_x)
}

/// A segmented-control button: dark when selected, light otherwise.
fn shot_seg(ui: &mut egui::Ui, label: &str, selected: bool) -> egui::Response {
    let (bg, fg) = if selected {
        (egui::Color32::from_gray(24), egui::Color32::WHITE)
    } else {
        (egui::Color32::from_gray(244), egui::Color32::from_gray(55))
    };
    ui.add(
        egui::Button::new(egui::RichText::new(label).color(fg).size(12.0))
            .fill(bg)
            .stroke(egui::Stroke::new(1.0, egui::Color32::from_gray(214)))
            .rounding(egui::Rounding::same(5.0)),
    )
}

/// A pill-shaped token chip for inserting template placeholders.
fn shot_chip(ui: &mut egui::Ui, label: &str) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(label).monospace().size(11.0))
            .fill(egui::Color32::from_gray(238))
            .rounding(egui::Rounding::same(9.0)),
    )
}
