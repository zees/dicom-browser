//! Value Representation definitions, copied from DICOM PS3.5 Table 6.2-1
//! "DICOM Value Representations"
//! (<https://dicom.nema.org/medical/dicom/current/output/chtml/part05/sect_6.2.html>).
//!
//! Generated from the published HTML table; the text is the Standard's, only
//! whitespace is normalised and superscripts are rendered as Unicode (2³²).
//! Cross-references such as "see Note in Section 6.2" point into that section.

/// One row of PS3.5 Table 6.2-1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VrDefinition {
    /// Two-letter VR code, e.g. `"DS"`.
    pub code: &'static str,
    /// VR name, e.g. `"Decimal String"`.
    pub name: &'static str,
    pub definition: &'static str,
    pub character_repertoire: &'static str,
    pub length_of_value: &'static str,
}

/// URL of the section the definitions were copied from.
pub const VR_SOURCE_URL: &str =
    "https://dicom.nema.org/medical/dicom/current/output/chtml/part05/sect_6.2.html";

/// Looks up the definition of a two-letter VR code (case-sensitive, surrounding
/// whitespace ignored). Returns `None` for unknown codes.
pub fn vr_definition(code: &str) -> Option<&'static VrDefinition> {
    let code = code.trim();
    VR_DEFINITIONS.iter().find(|d| d.code == code)
}

/// Definitions for every VR code in a display string such as `"US"` or the
/// ambiguous `"US or SS"` / `"OB/OW"`, in order of appearance, without repeats.
pub fn vr_definitions_in(text: &str) -> Vec<&'static VrDefinition> {
    let mut out: Vec<&'static VrDefinition> = Vec::new();
    for word in text.split(|c: char| !c.is_ascii_alphabetic()) {
        if let Some(d) = vr_definition(word)
            && !out.iter().any(|o| o.code == d.code)
        {
            out.push(d);
        }
    }
    out
}

/// PS3.5 Table 6.2-1, in the Standard's order.
pub static VR_DEFINITIONS: &[VrDefinition] = &[
    VrDefinition {
        code: "AE",
        name: r#"Application Entity"#,
        definition: r#"A string of characters that identifies an Application Entity with leading and trailing spaces (20H) being non-significant. A Value consisting solely of spaces shall not be used."#,
        character_repertoire: r#"Default Character Repertoire excluding character code 5CH (the BACKSLASH "\" in ISO-IR 6), and all control characters."#,
        length_of_value: r#"16 bytes maximum"#,
    },
    VrDefinition {
        code: "AS",
        name: r#"Age String"#,
        definition: r#"A string of characters with one of the following formats -- nnnD, nnnW, nnnM, nnnY; where nnn shall contain the number of days for D, weeks for W, months for M, or years for Y.

Example: "018M" would represent an age of 18 months."#,
        character_repertoire: r#""0"-"9", "D", "W", "M", "Y" of Default Character Repertoire"#,
        length_of_value: r#"4 bytes fixed"#,
    },
    VrDefinition {
        code: "AT",
        name: r#"Attribute Tag"#,
        definition: r#"Ordered pair of 16-bit unsigned integers that is the Value of a Data Element Tag.

Example: A Data Element Tag of (0018,00FF) would be encoded as a series of 4 bytes in a Little-Endian Transfer Syntax as 18H,00H,FFH,00H.

Note

The encoding of an AT Value is exactly the same as the encoding of a Data Element Tag as defined in Section 7."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"4 bytes fixed"#,
    },
    VrDefinition {
        code: "CS",
        name: r#"Code String"#,
        definition: r#"A string of characters identifying a controlled concept. Leading or trailing spaces (20H) are not significant.

Alternatively, in the context of a Query with Empty Value Matching (see PS3.4), a string of two QUOTATION MARK characters, representing an empty key Value."#,
        character_repertoire: r#"Uppercase characters, "0"-"9", the SPACE character, and underscore "_", of the Default Character Repertoire

In the context of a Query with Empty Value Matching (see PS3.4), the QUOTATION MARK character is allowed."#,
        length_of_value: r#"16 bytes maximum

In the context of a Query with Empty Value Matching (see PS3.4), the length is 2 bytes fixed."#,
    },
    VrDefinition {
        code: "DA",
        name: r#"Date"#,
        definition: r#"A string of characters of the format YYYYMMDD; where YYYY shall contain year, MM shall contain the month, and DD shall contain the day, interpreted as a date of the Gregorian calendar system.

Example:

•

"19930822" would represent August 22, 1993.

Note

•

The ACR-NEMA Standard 300 (predecessor to DICOM) supported a string of characters of the format YYYY.MM.DD for this VR. Use of this format is not compliant.

•

See also DT VR in this table.

•

Dates before year 1582, e.g., used for dating historical or archeological items, are interpreted as proleptic Gregorian calendar dates, unless otherwise specified.

Alternatively, in the context of a Query with Empty Value Matching (see PS3.4), a string of two QUOTATION MARK characters, representing an empty key Value."#,
        character_repertoire: r#""0"-"9" of Default Character Repertoire

In the context of a Query with Range Matching (see PS3.4), the character "-" is allowed, and a trailing SPACE character is allowed for padding.

In the context of a Query with Empty Value Matching (see PS3.4), the QUOTATION MARK character is allowed."#,
        length_of_value: r#"8 bytes fixed

In the context of a Query with Range Matching (see PS3.4), the length is 18 bytes maximum.

In the context of a Query with Empty Value Matching (see PS3.4), the length is 2 bytes fixed."#,
    },
    VrDefinition {
        code: "DS",
        name: r#"Decimal String"#,
        definition: r#"A string of characters representing either a fixed point number or a floating point number. A fixed point number shall contain only the characters 0-9 with an optional leading "+" or "-" and an optional "." to mark the decimal point. A floating point number shall be conveyed as defined in ANSI X3.9, with an "E" or "e" to indicate the start of the exponent. Decimal Strings may be padded with leading or trailing spaces. Embedded spaces are not allowed.

Note

Data Elements with multiple Values using this VR may not be properly encoded if Explicit-VR Transfer Syntax is used and the VL of this Data Element exceeds 65534 bytes."#,
        character_repertoire: r#""0"-"9", "+", "-", "E", "e", "." and the SPACE character of Default Character Repertoire"#,
        length_of_value: r#"16 bytes maximum"#,
    },
    VrDefinition {
        code: "DT",
        name: r#"Date Time"#,
        definition: r#"A concatenated date-time character string in the format:

YYYYMMDDHHMMSS.FFFFFF&ZZXX

The components of this string, from left to right, are YYYY = Year, MM = Month, DD = Day, HH = Hour (range "00" - "23"), MM = Minute (range "00" - "59"), SS = Second (range "00" - "60").

FFFFFF = Fractional Second contains a fractional part of a second as small as 1 millionth of a second (range "000000" - "999999").

&ZZXX is an optional suffix for offset from Coordinated Universal Time (UTC), where & = "+" or "-", and ZZ = Hours and XX = Minutes of offset.

The year, month, and day shall be interpreted as a date of the Gregorian calendar system.

A 24-hour clock is used. Midnight shall be represented by only "0000" since "2400" would violate the hour range.

The Fractional Second component, if present, shall contain 1 to 6 digits. If Fractional Second is unspecified the preceding "." shall not be included. The offset suffix, if present, shall contain 4 digits. The string may be padded with trailing SPACE characters. Leading and embedded spaces are not allowed.

A component that is omitted from the string is termed a null component. Trailing null components of Date Time indicate that the Value is not precise to the precision of those components. The YYYY component shall not be null. Non-trailing null components are prohibited. The optional suffix is not considered as a component.

A Date Time Value without the optional suffix is interpreted to be in the local time zone of the application creating the Data Element, unless explicitly specified by the Timezone Offset From UTC (0008,0201).

UTC offsets are calculated as "local time minus UTC". The offset for a Date Time Value in UTC shall be +0000.

Alternatively, in the context of a Query with Empty Value Matching (see PS3.4), a string of two QUOTATION MARK characters, representing an empty key Value.

Note

•

The range of the offset is -1200 to +1400. The offset for United States Eastern Standard Time is -0500. The offset for Japan Standard Time is +0900.

•

The RFC 2822 use of -0000 as an offset to indicate local time is not allowed.

•

A Date Time Value of 195308 means August 1953, not specific to particular day. A Date Time Value of 19530827111300.0 means August 27, 1953, 11;13 a.m. accurate to 1/10th second.

•

The Second component may have a Value of 60 only for a leap second.

•

The offset may be included regardless of null components; e.g., 2007-0500 is a legal Value."#,
        character_repertoire: r#""0"-"9", "+", "-", "." and the SPACE character of Default Character Repertoire

In the context of a Query with Empty Value Matching (see PS3.4), the QUOTATION MARK character is allowed."#,
        length_of_value: r#"26 bytes maximum

In the context of a Query with Range Matching (see PS3.4), the length is 54 bytes maximum.

In the context of a Query with Empty Value Matching (see PS3.4), the length is 2 bytes fixed."#,
    },
    VrDefinition {
        code: "FL",
        name: r#"Floating Point Single"#,
        definition: r#"Single precision binary floating point value represented in [IEEE 754] binary32 format. All [IEEE 754] values are permitted, including NaN (Not a Number) and infinity values."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"4 bytes fixed"#,
    },
    VrDefinition {
        code: "FD",
        name: r#"Floating Point Double"#,
        definition: r#"Double precision binary floating point value represented in [IEEE 754] binary64 format. All [IEEE 754] values are permitted, including NaN (Not a Number) and infinity values."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"8 bytes fixed"#,
    },
    VrDefinition {
        code: "IS",
        name: r#"Integer String"#,
        definition: r#"A string of characters representing an Integer in base-10 (decimal), shall contain only the characters 0 - 9, with an optional leading "+" or "-". It may be padded with leading and/or trailing spaces. Embedded spaces are not allowed.

The integer, n, represented shall be in the range:

- 2³¹ <= n <= (2³¹-1)."#,
        character_repertoire: r#""0"-"9", "+", "-" and the SPACE character of Default Character Repertoire"#,
        length_of_value: r#"12 bytes maximum"#,
    },
    VrDefinition {
        code: "LO",
        name: r#"Long String"#,
        definition: r#"A character string that may be padded with leading and/or trailing spaces. The character code 5CH (the BACKSLASH "\" in ISO-IR 6) shall not be present, as it is used as the delimiter between Values in multi-valued Data Elements. The string shall not have Control Characters except for ESC."#,
        character_repertoire: r#"Default Character Repertoire and/or as defined by (0008,0005) excluding character code 5CH (the BACKSLASH "\" in ISO-IR 6), and all Control Characters except ESC when used for [ISO/IEC 2022] escape sequences."#,
        length_of_value: r#"64 chars maximum (see Note in Section 6.2)"#,
    },
    VrDefinition {
        code: "LT",
        name: r#"Long Text"#,
        definition: r#"A character string that may contain one or more paragraphs. It may contain the Graphic Character set and the Control Characters, TAB (see Note 3), CR, LF, FF, and ESC. It may be padded with trailing spaces, which may be ignored, but leading spaces are considered to be significant. Data Elements with this VR shall not be multi-valued and therefore character code 5CH (the BACKSLASH "\" in ISO-IR 6) may be used."#,
        character_repertoire: r#"Default Character Repertoire and/or as defined by (0008,0005) excluding Control Characters except TAB, LF, FF, CR (and ESC when used for [ISO/IEC 2022] escape sequences)."#,
        length_of_value: r#"10240 chars maximum (see Note in Section 6.2)"#,
    },
    VrDefinition {
        code: "OB",
        name: r#"Other Byte"#,
        definition: r#"An octet-stream where the encoding of the contents is specified by the negotiated Transfer Syntax. OB is a VR that is insensitive to byte ordering (see Section 7.3). The octet-stream shall be padded with a single trailing NULL byte value (00H) when necessary to achieve even length."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"2³²-2 bytes maximum, except when Value Length is Undefined Length if and only if permitted by the Transfer Syntax for the Data Element (see Section 7.1.1)"#,
    },
    VrDefinition {
        code: "OD",
        name: r#"Other Double"#,
        definition: r#"A stream of [IEEE 754] binary64 values. All [IEEE 754] values are permitted, including NaN (Not a Number) and infinity values. OD is a VR that requires byte swapping within each 64-bit word when changing byte ordering (see Section 7.3)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"2³²-8 bytes maximum"#,
    },
    VrDefinition {
        code: "OF",
        name: r#"Other Float"#,
        definition: r#"A stream of [IEEE 754] binary32 values. All [IEEE 754] values are permitted, including NaN (Not a Number) and infinity values. OF is a VR that requires byte swapping within each 32-bit word when changing byte ordering (see Section 7.3)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"2³²-4 bytes maximum"#,
    },
    VrDefinition {
        code: "OL",
        name: r#"Other Long"#,
        definition: r#"A stream of 32-bit words where the encoding of the contents is specified by the negotiated Transfer Syntax. OL is a VR that requires byte swapping within each word when changing byte ordering (see Section 7.3)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"2³²-4 bytes maximum"#,
    },
    VrDefinition {
        code: "OV",
        name: r#"Other 64-bit Very Long"#,
        definition: r#"A stream of 64-bit words where the encoding of the contents is specified by the negotiated Transfer Syntax. OV is a VR that requires byte swapping within each word when changing byte ordering (see Section 7.3)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"2³²-8 bytes maximum"#,
    },
    VrDefinition {
        code: "OW",
        name: r#"Other Word"#,
        definition: r#"A stream of 16-bit words where the encoding of the contents is specified by the negotiated Transfer Syntax. OW is a VR that requires byte swapping within each word when changing byte ordering (see Section 7.3)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"2³²-2 bytes maximum"#,
    },
    VrDefinition {
        code: "PN",
        name: r#"Person Name"#,
        definition: r#"A character string encoded using a 5 component convention. The character code 5CH (the BACKSLASH "\" in ISO-IR 6) shall not be present, as it is used as the delimiter between Values in multi-valued Data Elements. The string may be padded with trailing spaces. For human use, the five components in their order of occurrence are: family name complex, given name complex, middle name, name prefix, name suffix.

Note

HL7 prohibits leading spaces within a component; DICOM allows leading and trailing spaces and considers them insignificant.

Any of the five components may be an empty string. The component delimiter shall be the caret "" character (5EH). There shall be no more than four component delimiters, i.e., none after the last component if all components are present. Delimiters are required for interior null components. Trailing null components and their delimiters may be omitted. Multiple entries are permitted in each component and are encoded as natural text strings, in the format preferred by the named person.

For veterinary use, the first two of the five components in their order of occurrence are: responsible party family name or responsible organization name, patient name. The remaining components are not used and shall not be present.

This group of five components is referred to as a Person Name component group.

For the purpose of writing names in ideographic characters and in phonetic characters, up to 3 groups of components (see Annex H, Annex I and Annex J) may be used. The delimiter for component groups shall be the equals character "=" (3DH). There shall be no more than two component group delimiters, i.e., none after the last component group if all component groups are present. The three component groups of components in their order of occurrence are: an alphabetic representation, an ideographic representation, and a phonetic representation.

Any component group may be absent, including the first component group. In this case, the person name may start with one or more "=" delimiters. Delimiters are required for interior null component groups. Trailing null component groups and their delimiters may be omitted.

Precise semantics are defined for each component group. See Section 6.2.1.2.

For examples and notes, see Section 6.2.1.1."#,
        character_repertoire: r#"Default Character Repertoire and/or as defined by (0008,0005) excluding character code 5CH (the BACKSLASH "\" in ISO-IR 6) and all Control Characters except ESC when used for [ISO/IEC 2022] escape sequences."#,
        length_of_value: r#"64 chars maximum per component group

(see Note in Section 6.2)"#,
    },
    VrDefinition {
        code: "SH",
        name: r#"Short String"#,
        definition: r#"A character string that may be padded with leading and/or trailing spaces. The character code 05CH (the BACKSLASH "\" in ISO-IR 6) shall not be present, as it is used as the delimiter between Values for multi-valued Data Elements. The string shall not have Control Characters except ESC."#,
        character_repertoire: r#"Default Character Repertoire and/or as defined by (0008,0005) excluding character code 5CH (the BACKSLASH "\" in ISO-IR 6) and all Control Characters except ESC when used for [ISO/IEC 2022] escape sequences."#,
        length_of_value: r#"16 chars maximum (see Note in Section 6.2)"#,
    },
    VrDefinition {
        code: "SL",
        name: r#"Signed Long"#,
        definition: r#"Signed binary integer 32 bits long in 2's complement form.

Represents an integer n in the range:

- 2³¹ <= n <= (2³¹-1)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"4 bytes fixed"#,
    },
    VrDefinition {
        code: "SQ",
        name: r#"Sequence of Items"#,
        definition: r#"Value is a Sequence of zero or more Items, as defined in Section 7.5."#,
        character_repertoire: r#"not applicable (see Section 7.5)"#,
        length_of_value: r#"2³²-2 bytes maximum (see Section 7.5)"#,
    },
    VrDefinition {
        code: "SS",
        name: r#"Signed Short"#,
        definition: r#"Signed binary integer 16 bits long in 2's complement form. Represents an integer n in the range:

- 2¹⁵ <= n <= (2¹⁵-1)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"2 bytes fixed"#,
    },
    VrDefinition {
        code: "ST",
        name: r#"Short Text"#,
        definition: r#"A character string that may contain one or more paragraphs. It may contain the Graphic Character set and the Control Characters, TAB (see Note 3), CR, LF, FF, and ESC. It may be padded with trailing spaces, which may be ignored, but leading spaces are considered to be significant. Data Elements with this VR shall not be multi-valued and therefore character code 5CH (the BACKSLASH "\" in ISO-IR 6) may be used."#,
        character_repertoire: r#"Default Character Repertoire and/or as defined by (0008,0005) excluding Control Characters except TAB, LF, FF, CR (and ESC when used for [ISO/IEC 2022] escape sequences)."#,
        length_of_value: r#"1024 chars maximum (see Note in Section 6.2)"#,
    },
    VrDefinition {
        code: "SV",
        name: r#"Signed 64-bit Very Long"#,
        definition: r#"Signed binary integer 64 bits long. Represents an integer n in the range:

- 2⁶³ <= n <= (2⁶³-1)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"8 bytes fixed"#,
    },
    VrDefinition {
        code: "TM",
        name: r#"Time"#,
        definition: r#"A string of characters of the format HHMMSS.FFFFFF; where HH contains hours (range "00" - "23"), MM contains minutes (range "00" - "59"), SS contains seconds (range "00" - "60"), and FFFFFF contains a fractional part of a second as small as 1 millionth of a second (range "000000" - "999999"). A 24-hour clock is used. Midnight shall be represented by only "0000" since "2400" would violate the hour range.
The string may be padded with trailing spaces. Leading and embedded spaces are not allowed.

One or more of the components MM, SS, or FFFFFF may be unspecified as long as every component to the right of an unspecified component is also unspecified, which indicates that the Value is not precise to the precision of those unspecified components.

The FFFFFF component, if present, shall contain 1 to 6 digits. If FFFFFF is unspecified the preceding "." shall not be included.

Examples:

•

"070907.0705 " represents a time of 7 hours, 9 minutes and 7.0705 seconds.

•

"1010" represents a time of 10 hours, and 10 minutes.

•

"021 " is an invalid Value.

Note

•

The ACR-NEMA Standard 300 (predecessor to DICOM) supported a string of characters of the format HH:MM:SS.frac for this VR. Use of this format is not compliant.

•

See also DT VR in this table.

•

The SS component may have a Value of 60 only for a leap second.

Alternatively, in the context of a Query with Empty Value Matching (see PS3.4), a string of two QUOTATION MARK characters, representing an empty key Value."#,
        character_repertoire: r#""0"-"9", "." and the SPACE character of Default Character Repertoire

In the context of a Query with Range Matching (see PS3.4), the character "-" is allowed.

In the context of a Query with Empty Value Matching (see PS3.4), the QUOTATION MARK character is allowed."#,
        length_of_value: r#"14 bytes maximum

In the context of a Query with Range Matching (see PS3.4), the length is 28 bytes maximum.

In the context of a Query with Empty Value Matching (see PS3.4), the length is 2 bytes fixed."#,
    },
    VrDefinition {
        code: "UC",
        name: r#"Unlimited Characters"#,
        definition: r#"A character string that may be of unlimited length that may be padded with trailing spaces. The character code 5CH (the BACKSLASH "\" in ISO-IR 6) shall not be present, as it is used as the delimiter between Values in multi-valued Data Elements. The string shall not have Control Characters except for ESC."#,
        character_repertoire: r#"Default Character Repertoire and/or as defined by (0008,0005) excluding character code 5CH (the BACKSLASH "\" in ISO-IR 6), and all Control Characters except ESC when used for [ISO/IEC 2022] escape sequences."#,
        length_of_value: r#"2³²-2 bytes maximum

See Note 2"#,
    },
    VrDefinition {
        code: "UI",
        name: r#"Unique Identifier (UID)"#,
        definition: r#"A character string containing a UID that is used to uniquely identify a wide variety of items. The UID is a series of numeric components separated by the period "." character. If a Value Field containing one or more UIDs is an odd number of bytes in length, the Value Field shall be padded with a single trailing NULL (00H) character to ensure that the Value Field is an even number of bytes in length. See Section 9 and Annex B for a complete specification and examples."#,
        character_repertoire: r#""0"-"9", "." of Default Character Repertoire"#,
        length_of_value: r#"64 bytes maximum"#,
    },
    VrDefinition {
        code: "UL",
        name: r#"Unsigned Long"#,
        definition: r#"Unsigned binary integer 32 bits long. Represents an integer n in the range:

0 <= n <= (2³²-1)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"4 bytes fixed"#,
    },
    VrDefinition {
        code: "UN",
        name: r#"Unknown"#,
        definition: r#"An octet-stream where the encoding of the contents is unknown (see Section 6.2.2)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"Any length valid for any of the other DICOM Value Representations"#,
    },
    VrDefinition {
        code: "UR",
        name: r#"Universal Resource Identifier or Universal Resource Locator (URI/URL)"#,
        definition: r#"A string of characters that identifies a URI or a URL as defined in [RFC3986].
Leading spaces are not allowed.
Trailing spaces shall be ignored.
Data Elements with this VR shall not be multi-valued.

Alternatively, in the context of a Query with Empty Value Matching (see PS3.4), a string of two QUOTATION MARK characters, representing an empty key Value.

Note

Both absolute and relative URIs are permitted.
If the URI is relative, then it is relative to the base URI of the object within which it is contained, or to a base URI in another Attribute as specified by the Information Object Definition."#,
        character_repertoire: r#"The subset of the Default Character Repertoire required for the URI as defined in IETF RFC3986 Section 2, plus the space (20H) character permitted only as trailing padding.

Characters outside the permitted character set must be "percent encoded".

Note

The BACKSLASH (5CH) character is among those disallowed in URIs.

In the context of a Query with Empty Value Matching (see PS3.4), the QUOTATION MARK character is allowed."#,
        length_of_value: r#"2³²-2 bytes maximum.

See Note 2.

In the context of a Query with Empty Value Matching (see PS3.4), the length is 2 bytes fixed."#,
    },
    VrDefinition {
        code: "US",
        name: r#"Unsigned Short"#,
        definition: r#"Unsigned binary integer 16 bits long. Represents an integer n in the range:

0 <= n <= (2¹⁶-1)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"2 bytes fixed"#,
    },
    VrDefinition {
        code: "UT",
        name: r#"Unlimited Text"#,
        definition: r#"A character string that may contain one or more paragraphs. It may contain the Graphic Character set and the Control Characters, TAB (see Note 3), CR, LF, FF, and ESC. It may be padded with trailing spaces, which may be ignored, but leading spaces are considered to be significant. Data Elements with this VR shall not be multi-valued and therefore character code 5CH (the BACKSLASH "\" in ISO-IR 6) may be used."#,
        character_repertoire: r#"Default Character Repertoire and/or as defined by (0008,0005) excluding Control Characters except TAB, LF, FF, CR (and ESC when used for [ISO/IEC 2022] escape sequences)."#,
        length_of_value: r#"2³²-2 bytes maximum

See Note 2"#,
    },
    VrDefinition {
        code: "UV",
        name: r#"Unsigned 64-bit Very Long"#,
        definition: r#"Unsigned binary integer 64 bits long. Represents an integer n in the range:

0 <= n <= (2⁶⁴-1)."#,
        character_repertoire: r#"not applicable"#,
        length_of_value: r#"8 bytes fixed"#,
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn covers_every_vr_once() {
        let codes: Vec<&str> = VR_DEFINITIONS.iter().map(|d| d.code).collect();
        for vr in [
            "AE", "AS", "AT", "CS", "DA", "DS", "DT", "FL", "FD", "IS", "LO", "LT", "OB", "OD",
            "OF", "OL", "OV", "OW", "PN", "SH", "SL", "SQ", "SS", "ST", "SV", "TM", "UC", "UI",
            "UL", "UN", "UR", "US", "UT", "UV",
        ] {
            assert_eq!(codes.iter().filter(|c| **c == vr).count(), 1, "{vr}");
        }
        assert_eq!(codes.len(), 34);
        for d in VR_DEFINITIONS {
            assert!(!d.name.is_empty() && !d.definition.is_empty(), "{}", d.code);
            assert!(!d.character_repertoire.is_empty() && !d.length_of_value.is_empty());
        }
    }

    #[test]
    fn lookup() {
        assert_eq!(vr_definition(" DS ").unwrap().name, "Decimal String");
        assert_eq!(
            vr_definition("UI").unwrap().length_of_value,
            "64 bytes maximum"
        );
        assert!(vr_definition("XX").is_none());
        assert!(vr_definition("").is_none());
        let both: Vec<_> = vr_definitions_in("US or SS")
            .iter()
            .map(|d| d.code)
            .collect();
        assert_eq!(both, ["US", "SS"]);
        assert!(vr_definitions_in("—").is_empty());
    }
}
