use super::read_bits::{Bitreader, DemoParserError};
use crate::first_pass::parser_settings::FirstPassParser;
use crate::second_pass::parser_settings::SecondPassParser;
use csgoproto::CMsgPlayerInfo;
use csgoproto::CsvcMsgCreateStringTable;
use csgoproto::CsvcMsgUpdateStringTable;
use prost::Message;
use snap::raw::Decoder;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct UserinfoTableSchema {
    pub table_id: usize,
    pub user_data_fixed: bool,
    pub user_data_size: i32,
    pub flags: i32,
    pub var_bit_counts: bool,
}
#[derive(Clone, Debug)]
pub struct StringTable {
    name: String,
    user_data_size: i32,
    user_data_fixed: bool,
    #[allow(dead_code)]
    data: Vec<StringTableEntry>,
    flags: i32,
    var_bit_counts: bool,
}
#[derive(Clone, Debug)]
pub struct StringTableEntry {
    pub idx: i32,
    pub key: String,
    pub value: Vec<u8>,
}
#[derive(Clone, Debug)]
pub struct UserInfo {
    pub steamid: u64,
    pub name: String,
    pub userid: i32,
    pub is_hltv: bool,
}

impl<'a> FirstPassParser<'a> {
    pub fn update_string_table(&mut self, bytes: &[u8]) -> Result<(), DemoParserError> {
        let table = CsvcMsgUpdateStringTable::decode(bytes).map_err(|_| DemoParserError::MalformedMessage)?;

        if let Some(schema) = self.userinfo_table_schema.clone() {
            if table.table_id() as usize == schema.table_id {
                let _ = apply_userinfo_entries_to_map(
                    &mut self.stringtable_players,
                    table.string_data(),
                    table.num_changed_entries(),
                    &schema,
                );
                return Ok(());
            }
        }

        let st = self.string_tables.get(table.table_id() as usize).ok_or(DemoParserError::StringTableNotFound)?;
        self.parse_string_table(
            table.string_data().to_vec(),
            table.num_changed_entries(),
            st.name.clone(),
            st.user_data_fixed,
            st.user_data_size,
            st.flags,
            st.var_bit_counts,
        )?;
        Ok(())
    }

    pub fn parse_create_stringtable(&mut self, bytes: &[u8]) -> Result<(), DemoParserError> {
        let table = CsvcMsgCreateStringTable::decode(bytes).map_err(|_| DemoParserError::MalformedMessage)?;
        let table_id = self.string_table_count;
        self.string_table_count += 1;

        if table.name() == "userinfo" {
            let schema = UserinfoTableSchema {
                table_id,
                user_data_fixed: table.user_data_fixed_size(),
                user_data_size: table.user_data_size(),
                flags: table.flags(),
                var_bit_counts: table.using_varint_bitcounts(),
            };
            self.userinfo_table_schema = Some(schema.clone());
            let bytes = match table.data_compressed() {
                true => snap::raw::Decoder::new()
                    .decompress_vec(table.string_data())
                    .map_err(|_| DemoParserError::MalformedMessage)?,
                false => table.string_data().to_vec(),
            };
            self.stringtable_players.clear();
            let _ = apply_userinfo_entries_to_map(&mut self.stringtable_players, &bytes, table.num_entries(), &schema);
            self.string_tables.push(StringTable {
                data: vec![],
                name: table.name().to_string(),
                user_data_size: table.user_data_size(),
                user_data_fixed: table.user_data_fixed_size(),
                flags: table.flags(),
                var_bit_counts: table.using_varint_bitcounts(),
            });
            return Ok(());
        }

        if !(table.name() == "instancebaseline" || table.name() == "userinfo") {
            return Ok(());
        }
        let bytes = match table.data_compressed() {
            true => snap::raw::Decoder::new()
                .decompress_vec(table.string_data())
                .map_err(|_| DemoParserError::MalformedMessage)?,
            false => table.string_data().to_vec(),
        };
        self.parse_string_table(
            bytes,
            table.num_entries(),
            table.name().to_string(),
            table.user_data_fixed_size(),
            table.user_data_size(),
            table.flags(),
            table.using_varint_bitcounts(),
        )?;
        Ok(())
    }
    pub fn parse_string_table(
        &mut self,
        bytes: Vec<u8>,
        n_updates: i32,
        name: String,
        udf: bool,
        user_data_size: i32,
        flags: i32,
        variant_bit_count: bool,
    ) -> Result<(), DemoParserError> {
        let mut bitreader = Bitreader::new(&bytes);
        let mut idx = -1;
        let mut keys: Vec<String> = vec![];
        let mut items = vec![];

        for _upd in 0..n_updates {
            let mut key = "".to_owned();
            let mut value = vec![];

            // Increment index
            match bitreader.read_boolean()? {
                true => idx += 1,
                false => idx += (bitreader.read_varint()? + 1) as i32,
            };
            // Does the value have a key
            if bitreader.read_boolean()? {
                // Should we refer back to history (similar to LZ77)
                match bitreader.read_boolean()? {
                    // If no history then just read the data as one string
                    false => key = key.to_owned() + &bitreader.read_string()?,
                    // Refer to history
                    true => {
                        // How far into history we should look
                        let position = bitreader.read_nbits(5)?;
                        // How many bytes in a row, starting from distance ago, should be copied
                        let length = bitreader.read_nbits(5)?;

                        if position >= keys.len() as u32 {
                            key = key.to_owned() + &bitreader.read_string()?;
                        } else {
                            if let Some(s) = &keys.get(position as usize) {
                                if length > s.len() as u32 {
                                    key = key.to_owned() + &s + &bitreader.read_string()?;
                                } else {
                                    key = key.to_owned() + &s.get(0..length as usize).unwrap_or("") + &bitreader.read_string()?;
                                }
                            }
                        }
                    }
                }
                if keys.len() >= 32 {
                    keys.remove(0);
                }
                keys.push(key.clone());
                // Does the entry have a value
                if bitreader.read_boolean()? {
                    let bits: u32;
                    let mut is_compressed = false;

                    match udf {
                        true => bits = user_data_size as u32,
                        false => {
                            if (flags & 0x1) != 0 {
                                is_compressed = bitreader.read_boolean()?;
                            }
                            if variant_bit_count {
                                bits = bitreader.read_u_bit_var()? * 8;
                            } else {
                                bits = bitreader.read_nbits(17)? * 8;
                            }
                        }
                    }
                    value = bitreader.read_n_bytes((bits.checked_div(8).unwrap_or(0)) as usize)?;
                    value = if is_compressed {
                        match Decoder::new().decompress_vec(&value) {
                            Ok(bytes) => bytes,
                            Err(_) => return Err(DemoParserError::MalformedMessage),
                        }
                    } else {
                        value
                    };
                }
                if name == "userinfo" {
                    if let Ok(player) = parse_userinfo(&value) {
                        if player.steamid != 0 {
                            self.stringtable_players.insert(player.userid, player);
                        }
                    }
                }
                if name == "instancebaseline" {
                    match key.parse::<u32>() {
                        Ok(cls_id) => self.baselines.insert(cls_id, value.clone()),
                        Err(_e) => None,
                    };
                }
                items.push(StringTableEntry { idx, key, value });
            }
        }
        self.string_tables.push(StringTable {
            data: items,
            name,
            user_data_size,
            user_data_fixed: udf,
            flags,
            var_bit_counts: variant_bit_count,
        });
        Ok(())
    }
}
pub fn parse_userinfo(bytes: &[u8]) -> Result<UserInfo, DemoParserError> {
    let player = CMsgPlayerInfo::decode(bytes).map_err(|_| DemoParserError::MalformedMessage)?;
    Ok(UserInfo {
        is_hltv: player.ishltv(),
        steamid: player.xuid(),
        name: player.name().to_string(),
        userid: player.userid() & 0xff,
    })
}

/// Decode Source 2 string-table entries for `"userinfo"` only, tracking
/// players by string-table entry `idx` rather than `userid`.
///
/// Source 2 `CNetworkStringTable::ParseUpdate` increments `idx` by 1 when the
/// increment bit is set, and by `varint + 2` otherwise. Delta updates can set or
/// clear an existing slot's value without resending the key (`has_key` and
/// `has_value` are independent bits). Clearing a slot (`!has_value`, empty
/// payload, or `steamid == 0`) removes `idx` only, so player slot 0 is never
/// mistakenly evicted by an unrelated empty slot.
pub fn apply_userinfo_entries_to_map(
    players: &mut BTreeMap<i32, UserInfo>,
    bytes: &[u8],
    n_updates: i32,
    schema: &UserinfoTableSchema,
) -> Result<(), DemoParserError> {
    let mut bitreader = Bitreader::new(bytes);
    let mut idx: i32 = -1;
    let mut keys: Vec<String> = vec![];

    for _upd in 0..n_updates {
        let mut key = String::new();

        match bitreader.read_boolean()? {
            true => idx += 1,
            false => idx += (bitreader.read_varint()? + 2) as i32,
        };

        if bitreader.read_boolean()? {
            match bitreader.read_boolean()? {
                false => key.push_str(&bitreader.read_string()?),
                true => {
                    let position = bitreader.read_nbits(5)?;
                    let length = bitreader.read_nbits(5)?;
                    if position >= keys.len() as u32 {
                        key.push_str(&bitreader.read_string()?);
                    } else if let Some(s) = keys.get(position as usize) {
                        if length > s.len() as u32 {
                            key.push_str(s);
                            key.push_str(&bitreader.read_string()?);
                        } else {
                            key.push_str(s.get(0..length as usize).unwrap_or(""));
                            key.push_str(&bitreader.read_string()?);
                        }
                    }
                }
            }
            if keys.len() >= 32 {
                keys.remove(0);
            }
            keys.push(key);
        }

        if bitreader.read_boolean()? {
            const MAX_USERINFO_ENTRY_BYTES: usize = 1024 * 1024;
            let mut is_compressed = false;
            let n_bytes: usize = if schema.user_data_fixed {
                (schema.user_data_size as u32 / 8) as usize
            } else {
                if (schema.flags & 0x1) != 0 {
                    is_compressed = bitreader.read_boolean()?;
                }
                if schema.var_bit_counts {
                    bitreader.read_u_bit_var()? as usize
                } else {
                    bitreader.read_nbits(17)? as usize
                }
            };
            if n_bytes > bytes.len() || n_bytes > MAX_USERINFO_ENTRY_BYTES {
                return Err(DemoParserError::MalformedMessage);
            }
            let raw = bitreader.read_n_bytes(n_bytes)?;
            let value = if is_compressed {
                Decoder::new()
                    .decompress_vec(&raw)
                    .map_err(|_| DemoParserError::MalformedMessage)?
            } else {
                raw
            };
            if value.is_empty() {
                players.remove(&idx);
            } else if let Ok(player) = parse_userinfo(&value) {
                if player.steamid == 0 {
                    players.remove(&idx);
                } else {
                    players.insert(idx, player);
                }
            }
        } else {
            players.remove(&idx);
        }
    }
    Ok(())
}

impl<'a> SecondPassParser<'a> {
    pub fn apply_userinfo_entries(
        &mut self,
        bytes: &[u8],
        n_updates: i32,
        schema: &UserinfoTableSchema,
    ) -> Result<(), DemoParserError> {
        apply_userinfo_entries_to_map(&mut self.stringtable_players, bytes, n_updates, schema)
    }

    pub fn update_string_table(&mut self, bytes: &[u8]) -> Result<(), DemoParserError> {
        let table = CsvcMsgUpdateStringTable::decode(bytes).map_err(|_| DemoParserError::MalformedMessage)?;
        if let Some(schema) = self.userinfo_table_schema.clone() {
            if table.table_id() as usize == schema.table_id {
                // Non-fatal: never fail an otherwise valid demo on a malformed userinfo delta.
                let _ = self.apply_userinfo_entries(
                    table.string_data(),
                    table.num_changed_entries(),
                    &schema,
                );
                return Ok(());
            }
        }
        match self.string_tables.get(table.table_id() as usize) {
            Some(st) => self.parse_string_table(
                table.string_data().to_vec(),
                table.num_changed_entries(),
                st.name.clone(),
                st.user_data_fixed,
                st.user_data_size,
                st.flags,
                st.var_bit_counts,
            )?,
            None => {
                return Ok(());
            }
        }
        Ok(())
    }
    pub fn parse_create_stringtable(&mut self, bytes: &[u8]) -> Result<(), DemoParserError> {
        let table = CsvcMsgCreateStringTable::decode(bytes).map_err(|_| DemoParserError::MalformedMessage)?;
        let bytes = match table.data_compressed() {
            true => snap::raw::Decoder::new()
                .decompress_vec(table.string_data())
                .map_err(|_| DemoParserError::MalformedMessage)?,
            false => table.string_data().to_vec(),
        };
        if table.name() == "userinfo" {
            let schema = UserinfoTableSchema {
                table_id: self.string_tables.len(),
                user_data_fixed: table.user_data_fixed_size(),
                user_data_size: table.user_data_size(),
                flags: table.flags(),
                var_bit_counts: table.using_varint_bitcounts(),
            };
            self.userinfo_table_schema = Some(schema.clone());
            self.stringtable_players.clear();
            let _ = self.apply_userinfo_entries(&bytes, table.num_entries(), &schema);
            self.string_tables.push(StringTable {
                data: vec![],
                name: table.name().to_string(),
                user_data_size: table.user_data_size(),
                user_data_fixed: table.user_data_fixed_size(),
                flags: table.flags(),
                var_bit_counts: table.using_varint_bitcounts(),
            });
            return Ok(());
        }
        self.parse_string_table(
            bytes,
            table.num_entries(),
            table.name().to_string(),
            table.user_data_fixed_size(),
            table.user_data_size(),
            table.flags(),
            table.using_varint_bitcounts(),
        )?;
        Ok(())
    }
    pub fn parse_string_table(
        &mut self,
        bytes: Vec<u8>,
        n_updates: i32,
        name: String,
        udf: bool,
        user_data_size: i32,
        flags: i32,
        variant_bit_count: bool,
    ) -> Result<(), DemoParserError> {
        let mut bitreader = Bitreader::new(&bytes);
        let mut idx = -1;
        let mut keys: Vec<String> = vec![];
        let mut items = vec![];

        for _upd in 0..n_updates {
            let mut key = "".to_owned();
            let mut value = vec![];

            // Increment index
            match bitreader.read_boolean()? {
                true => idx += 1,
                false => idx += (bitreader.read_varint()? + 1) as i32,
            };
            // Does the value have a key
            if bitreader.read_boolean()? {
                // Should we refer back to history (similar to LZ77)
                match bitreader.read_boolean()? {
                    // If no history then just read the data as one string
                    false => key = key.to_owned() + &bitreader.read_string()?,
                    // Refer to history
                    true => {
                        // How far into history we should look
                        let position = bitreader.read_nbits(5)?;
                        // How many bytes in a row, starting from distance ago, should be copied
                        let length = bitreader.read_nbits(5)?;

                        if position >= keys.len() as u32 {
                            key = key.to_owned() + &bitreader.read_string()?;
                        } else {
                            let s = &keys[position as usize];
                            if length > s.len() as u32 {
                                key = key.to_owned() + &s + &bitreader.read_string()?;
                            } else {
                                key = key.to_owned() + &s.get(0..length as usize).unwrap_or("") + &bitreader.read_string()?;
                            }
                        }
                    }
                }
                if keys.len() >= 32 {
                    keys.remove(0);
                }
                keys.push(key.clone());
                // Does the entry have a value
                if bitreader.read_boolean()? {
                    let bits: u32;
                    let mut is_compressed = false;

                    match udf {
                        true => bits = user_data_size as u32,
                        false => {
                            if (flags & 0x1) != 0 {
                                is_compressed = bitreader.read_boolean()?;
                            }
                            if variant_bit_count {
                                bits = bitreader.read_u_bit_var()? * 8;
                            } else {
                                bits = bitreader.read_nbits(17)? * 8;
                            }
                        }
                    }
                    value = bitreader.read_n_bytes((bits.checked_div(8).unwrap_or(0)) as usize)?;
                    value = if is_compressed {
                        match Decoder::new().decompress_vec(&value) {
                            Ok(bytes) => bytes,
                            Err(_) => return Err(DemoParserError::MalformedMessage),
                        }
                    } else {
                        value
                    };
                }
                if name == "userinfo" {
                    if let Ok(player) = parse_userinfo(&value) {
                        if player.steamid != 0 {
                            self.stringtable_players.insert(player.userid, player);
                        }
                    }
                }
                if name == "instancebaseline" {
                    match key.parse::<u32>() {
                        Ok(cls_id) => self.baselines.insert(cls_id, value.clone()),
                        Err(_e) => None,
                    };
                }
                items.push(StringTableEntry { idx, key, value });
            }
        }
        self.string_tables.push(StringTable {
            data: items,
            name,
            user_data_size,
            user_data_fixed: udf,
            flags,
            var_bit_counts: variant_bit_count,
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct BitWriter {
        bytes: Vec<u8>,
        bit_pos: usize,
    }

    impl BitWriter {
        fn new() -> Self {
            Self { bytes: vec![], bit_pos: 0 }
        }
        fn write_bit(&mut self, bit: bool) {
            let byte_idx = self.bit_pos / 8;
            let bit_in_byte = self.bit_pos % 8;
            if byte_idx >= self.bytes.len() {
                self.bytes.push(0);
            }
            if bit {
                self.bytes[byte_idx] |= 1 << bit_in_byte;
            }
            self.bit_pos += 1;
        }
        fn write_bits(&mut self, val: u32, n: usize) {
            for i in 0..n {
                self.write_bit(((val >> i) & 1) != 0);
            }
        }
        fn write_varint(&mut self, mut val: u32) {
            loop {
                let mut byte = (val & 0x7f) as u8;
                val >>= 7;
                if val != 0 {
                    byte |= 0x80;
                }
                self.write_bits(byte as u32, 8);
                if val == 0 {
                    break;
                }
            }
        }
        fn write_u_bit_var(&mut self, val: u32) {
            if val < 16 {
                self.write_bits(val, 4);
                self.write_bits(0, 2);
            } else if val < 256 {
                self.write_bits(val & 0xF, 4);
                self.write_bits(0b01, 2);
                self.write_bits(val >> 4, 4);
            } else {
                self.write_bits(val & 0xF, 4);
                self.write_bits(0b10, 2);
                self.write_bits(val >> 4, 8);
            }
        }
        fn write_bytes(&mut self, data: &[u8]) {
            for &b in data {
                self.write_bits(b as u32, 8);
            }
        }
    }

    fn test_schema() -> UserinfoTableSchema {
        UserinfoTableSchema {
            table_id: 2,
            user_data_fixed: false,
            user_data_size: 0,
            flags: 0,
            var_bit_counts: true,
        }
    }

    #[test]
    fn empty_slot_update_clears_target_slot_without_evicting_slot_zero() {
        let mut players = BTreeMap::new();
        players.insert(
            0,
            UserInfo {
                steamid: 76561198000000001,
                name: "SlotZero".to_string(),
                userid: 0,
                is_hltv: false,
            },
        );
        players.insert(
            8,
            UserInfo {
                steamid: 76561198000000008,
                name: "Leaver".to_string(),
                userid: 8,
                is_hltv: false,
            },
        );

        // Source 2 delta clearing slot 8: inc=false, varint=7 (-1 + 7 + 2 = 8), has_key=false, has_val=false.
        let mut w = BitWriter::new();
        w.write_bit(false);
        w.write_varint(7);
        w.write_bit(false);
        w.write_bit(false);

        apply_userinfo_entries_to_map(&mut players, &w.bytes, 1, &test_schema()).unwrap();
        assert!(players.contains_key(&0), "slot 0 must never be evicted by clearing slot 8");
        assert!(!players.contains_key(&8), "slot 8 must be cleared");
    }

    #[test]
    fn slot_reuse_replaces_existing_entry_and_zero_steamid_evicts_only_that_slot() {
        let mut players = BTreeMap::new();
        players.insert(
            0,
            UserInfo {
                steamid: 76561198000000001,
                name: "SlotZero".to_string(),
                userid: 0,
                is_hltv: false,
            },
        );
        players.insert(
            6,
            UserInfo {
                steamid: 76561198000000006,
                name: "Original".to_string(),
                userid: 6,
                is_hltv: false,
            },
        );

        // Replace slot 6 with a stand-in via has_key=false, has_val=true.
        let standin_pb = CMsgPlayerInfo {
            name: Some("StandIn".to_string()),
            xuid: Some(76561198000000099),
            userid: Some(6),
            ..Default::default()
        };
        let payload = standin_pb.encode_to_vec();

        let mut w = BitWriter::new();
        w.write_bit(false);
        w.write_varint(5); // -1 + 5 + 2 = 6
        w.write_bit(false); // has_key = false
        w.write_bit(true); // has_val = true
        w.write_u_bit_var(payload.len() as u32);
        w.write_bytes(&payload);

        apply_userinfo_entries_to_map(&mut players, &w.bytes, 1, &test_schema()).unwrap();
        assert_eq!(players[&0].steamid, 76561198000000001);
        assert_eq!(players[&6].steamid, 76561198000000099);
        assert_eq!(players[&6].name, "StandIn");

        // Now send a 0-length value for slot 6; must evict slot 6 only, leaving slot 0 intact.
        let mut w2 = BitWriter::new();
        w2.write_bit(false);
        w2.write_varint(5);
        w2.write_bit(false);
        w2.write_bit(true);
        w2.write_u_bit_var(0);
        apply_userinfo_entries_to_map(&mut players, &w2.bytes, 1, &test_schema()).unwrap();
        assert_eq!(players[&0].steamid, 76561198000000001);
        assert!(!players.contains_key(&6));
    }

    #[test]
    fn rejects_oversized_userinfo_entry_without_allocating() {
        let mut players = BTreeMap::new();
        let mut w = BitWriter::new();
        w.write_bit(true); // idx = 0
        w.write_bit(false); // has_key = false
        w.write_bit(true); // has_val = true
        // u_bit_var mode 3 (top 2 bits = 11): followed by 32-bit length = u32::MAX (~4 GB)
        w.write_bits(0x30, 6);
        w.write_bits(u32::MAX, 32);

        let err = apply_userinfo_entries_to_map(&mut players, &w.bytes, 1, &test_schema());
        assert!(matches!(err, Err(DemoParserError::MalformedMessage)));
    }
}
