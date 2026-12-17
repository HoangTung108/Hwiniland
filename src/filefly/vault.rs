//! User-bound DPAPI vault. Original files are never deleted.
use std::{fs::OpenOptions, io::{self, Read, Write, Seek, SeekFrom}, path::{Path, PathBuf}, ffi::c_void};
const MAGIC: &[u8;8] = b"FLYVLT01";
const CHUNK: usize = 65536;
#[repr(C)]
struct Blob { len: u32, ptr: *mut u8 }
#[link(name="crypt32")]
unsafe extern "system" {
    fn CryptProtectData(input:*const Blob, desc:*const u16, entropy:*const Blob, reserved:*mut c_void, prompt:*mut c_void, flags:u32, output:*mut Blob)->i32;
    fn CryptUnprotectData(input:*const Blob, desc:*mut *mut u16, entropy:*const Blob, reserved:*mut c_void, prompt:*mut c_void, flags:u32, output:*mut Blob)->i32;
}
#[link(name="kernel32")]
unsafe extern "system" { fn LocalFree(ptr:*mut c_void)->*mut c_void; }
#[link(name="bcrypt")]
unsafe extern "system" { fn BCryptGenRandom(alg:*mut c_void, buf:*mut u8, len:u32, flags:u32)->i32; }
fn invalid()->io::Error { io::Error::new(io::ErrorKind::InvalidData,"Invalid vault or authentication failed") }
fn crypt(data:&mut [u8], entropy:&mut [u8], encrypt:bool)->io::Result<Vec<u8>> {
    let input=Blob{len:data.len() as u32,ptr:data.as_mut_ptr()};
    let extra=Blob{len:entropy.len() as u32,ptr:entropy.as_mut_ptr()};
    let mut out=Blob{len:0,ptr:std::ptr::null_mut()};
    unsafe {
        let ok=if encrypt { CryptProtectData(&input,std::ptr::null(),&extra,std::ptr::null_mut(),std::ptr::null_mut(),1,&mut out) }
        else { CryptUnprotectData(&input,std::ptr::null_mut(),&extra,std::ptr::null_mut(),std::ptr::null_mut(),1,&mut out) };
        if ok==0 { return Err(io::Error::last_os_error()); }
        let result=if out.len==0 { Vec::new() } else { std::slice::from_raw_parts(out.ptr,out.len as usize).to_vec() };
        if !out.ptr.is_null() { for i in 0..out.len as usize { std::ptr::write_volatile(out.ptr.add(i),0); } LocalFree(out.ptr.cast()); }
        Ok(result)
    }
}
fn entropy(id:&[u8;16], index:u64)->[u8;32] { let mut e=[0;32]; e[..8].copy_from_slice(MAGIC); e[8..24].copy_from_slice(id); e[24..].copy_from_slice(&index.to_le_bytes()); e }
fn wipe(buf:&mut [u8]) { for b in buf { unsafe { std::ptr::write_volatile(b,0); } } }
fn encode(mut src:impl Read, mut dst:impl Write)->io::Result<()> {
    let mut id=[0;16];
    if unsafe { BCryptGenRandom(std::ptr::null_mut(),id.as_mut_ptr(),16,2) } !=0 { return Err(io::Error::other("Random generator failed")); }
    dst.write_all(MAGIC)?; dst.write_all(&id)?;
    let mut buf=vec![0;CHUNK+1]; let mut index=0u64;
    loop {
        let n=match src.read(&mut buf[1..]) { Ok(n)=>n, Err(e)=>{wipe(&mut buf); return Err(e);} }; buf[0]=if n==0 {1}else{0};
        let result=crypt(&mut buf[..n+1],&mut entropy(&id,index),true); wipe(&mut buf);
        let sealed=result?; dst.write_all(&(sealed.len() as u32).to_le_bytes())?; dst.write_all(&sealed)?;
        if n==0 { return Ok(()); } index=index.checked_add(1).ok_or_else(invalid)?;
    }
}
fn decode(mut src:impl Read, mut dst:impl Write)->io::Result<()> {
    let mut magic=[0;8]; let mut id=[0;16]; src.read_exact(&mut magic)?; if &magic!=MAGIC {return Err(invalid());} src.read_exact(&mut id)?;
    let mut index=0u64;
    let mut sealed=Vec::with_capacity(CHUNK+4096);
    loop {
        let mut len=[0;4]; src.read_exact(&mut len)?; let n=u32::from_le_bytes(len) as usize;
        if n==0 || n>CHUNK+4096 {return Err(invalid());}
        sealed.resize(n,0); src.read_exact(&mut sealed)?;
        let mut plain=crypt(&mut sealed,&mut entropy(&id,index),false)?;
        let result=match plain.first() { Some(0) if plain.len()>1 && plain.len()<=CHUNK+1 => dst.write_all(&plain[1..]).map(|_|false), Some(1) if plain.len()==1 => { let mut extra=[0]; src.read(&mut extra).and_then(|n|if n==0 {Ok(true)}else{Err(invalid())}) }, _=>Err(invalid()) };
        wipe(&mut plain); if result? {return Ok(());} index=index.checked_add(1).ok_or_else(invalid)?;
    }
}
pub fn process(path:&Path, restore:bool)->io::Result<PathBuf> {
    if !path.is_file() {return Err(invalid());}
    let name=path.file_name().ok_or_else(invalid)?;
    let mut output=name.to_os_string();
    if restore { if path.extension().and_then(|s|s.to_str())!=Some("flyvault") {return Err(invalid());} output.push(".restored"); } else {output.push(".flyvault");}
    let dest=path.with_file_name(output);
    if dest.exists() { return Err(io::Error::new(io::ErrorKind::AlreadyExists,"Output exists")); }
    use std::os::windows::fs::OpenOptionsExt;
    let mut src=OpenOptions::new().read(true).share_mode(1).open(path)?;
    if restore { decode(&mut src,io::sink())?; src.seek(SeekFrom::Start(0))?; }
    // Stage in the same directory. Publish only after full authentication and flush.
    let mut random=[0u8;16];
    if unsafe { BCryptGenRandom(std::ptr::null_mut(),random.as_mut_ptr(),16,2) } !=0 {
        return Err(io::Error::other("Random generator failed"));
    }
    let suffix=random.iter().map(|b|format!("{b:02x}")).collect::<String>();
    let stage=path.with_file_name(format!(".filefly-{suffix}.partial"));
    let mut dst=OpenOptions::new().write(true).create_new(true).open(&stage)?;
    let result=if restore {decode(src,&mut dst)}else{encode(src,&mut dst)}.and_then(|_|dst.sync_all());
    drop(dst);
    // hard_link is atomic and fails if destination already exists. No overwrite fallback.
    let result=result.and_then(|_|std::fs::hard_link(&stage,&dest));
    let cleanup=std::fs::remove_file(&stage);
    result?;
    cleanup?;
    Ok(dest)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn roundtrip_and_tamper() { for data in [vec![],vec![42;CHUNK*2+7]] {let mut sealed=Vec::new();encode(&data[..],&mut sealed).unwrap();let mut out=Vec::new();decode(&sealed[..],&mut out).unwrap();assert_eq!(data,out);let last=sealed.len()-1;sealed[last]^=1;assert!(decode(&sealed[..],io::sink()).is_err());assert!(decode(&sealed[..last],io::sink()).is_err());} }
}
