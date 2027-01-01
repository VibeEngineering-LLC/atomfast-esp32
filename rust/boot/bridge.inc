/* Hardware boundary compiled in the ESP-IDF bootloader utility unit.
 * The selected Rust archive supplies the profile and public digest. */
#include "esp32s3/rom/secure_boot.h"
#if CONFIG_SECURE_BOOT || CONFIG_SECURE_FLASH_ENC_ENABLED || CONFIG_SECURE_ENABLE_TEE || CONFIG_BOOTLOADER_APP_ANTI_ROLLBACK || CONFIG_BOOTLOADER_SKIP_VALIDATE_IN_DEEP_SLEEP || CONFIG_BOOTLOADER_SKIP_VALIDATE_ON_POWER_ON || CONFIG_BOOTLOADER_SKIP_VALIDATE_ALWAYS
#error Unsupported M1 boot configuration
#endif
#if !CONFIG_IDF_TARGET_ESP32S3 || !CONFIG_ESPTOOLPY_FLASHSIZE_32MB || CONFIG_PARTITION_TABLE_OFFSET != 0x8000
#error Wrong S1 target
#endif
#include "hal/wdt_hal.h"
#if !CONFIG_BOOTLOADER_WDT_ENABLE || CONFIG_BOOTLOADER_FACTORY_RESET || CONFIG_BOOTLOADER_APP_TEST
#error Incompatible boot path
#endif
extern int m1_decide(void);
#if AF_F1_READ_ONLY
#if CONFIG_BOOTLOADER_APP_ROLLBACK_ENABLE
#error F1 requires ROM USB-UART recovery only
#endif
#else
extern int m1_recover(uint32_t slot,const uint8_t *hash,uint64_t operation);
static uint64_t trial_operation;
#endif
__attribute__((noreturn)) void m1_service(void){
    wdt_hal_context_t wdt=RWDT_HAL_CONTEXT_DEFAULT();
    esp_rom_printf("M1 service required. No application started.\n");
    for(;;){
        wdt_hal_write_protect_disable(&wdt);
        wdt_hal_feed(&wdt);
        wdt_hal_write_protect_enable(&wdt);
        esp_rom_delay_us(100000);
    }
}
static int permitted = -1;
static uint8_t expected_hash[32];
extern const uint8_t af_boot_pin[32] __attribute__((aligned(4)));
extern const uint8_t af_boot_profile[32];
static const esp_partition_info_t s1[] = {
#include "s1.inc"
};
static bool correct_table(const bootloader_state_t *bs) {
    if (bs->app_count != 2 || bs->factory.size || bs->test.size ||
        bs->ota_info.offset != 0x10000 || bs->ota_info.size != 8192) return false;
    const esp_partition_info_t *p = bootloader_mmap(0x8000,4096);
    if (!p) return false;
    int n=0;
    bool good=esp_partition_table_verify(p,false,&n)==ESP_OK && n==15 &&
        sizeof(s1)==15*32 && !memcmp(s1,p,sizeof(s1));
    bootloader_munmap(p);
    return good;
}
int m1_read(uint32_t a,void *dst,size_t n) {
    uint32_t tmp[32];
    if (!n || n>sizeof(tmp) || n%4 || bootloader_flash_read(a,tmp,n,false)!=ESP_OK) return -1;
    memcpy(dst,tmp,n);
    return 0;
}
#if !AF_F1_READ_ONLY
int m1_program(uint32_t a,const void *src,size_t n) {
    uint32_t tmp[32];
    if (!n || n>sizeof(tmp) || n%4) return -1;
    memcpy(tmp,src,n);
    return bootloader_flash_write(a,tmp,n,false);
}
#endif
int m1_allow(uint32_t slot,const uint8_t *hash,uint64_t operation) {
    if (slot>1 || permitted!=-1) return -1;
    memcpy(expected_hash,hash,32);
#if AF_F1_READ_ONLY
    if(operation) return -1;
#else
    trial_operation=operation;
#endif
    permitted=(int)slot;
    return permitted;
}
static uint32_t base_of(uint32_t slot){return 0x40000+slot*0x500000;}
int m1_verify(uint32_t slot,const uint8_t *hash) {
    if(slot>1) return 0;
    const esp_partition_pos_t part={base_of(slot),0x500000};
    esp_image_header_t hdr;
    if(bootloader_flash_read(part.offset,&hdr,sizeof(hdr),false)!=ESP_OK ||
        hdr.magic!=ESP_IMAGE_HEADER_MAGIC || hdr.chip_id!=ESP_CHIP_ID_ESP32S3 ||
        !hdr.hash_appended || !hdr.segment_count || hdr.segment_count>ESP_IMAGE_MAX_SEGMENTS) return 0;
    const uint32_t cap=79*65536;
    uint32_t pos=sizeof(hdr);
    for(unsigned i=0;i<hdr.segment_count;i++){
        esp_image_segment_header_t seg;
        if(pos>cap-sizeof(seg) || bootloader_flash_read(part.offset+pos,&seg,sizeof(seg),false)!=ESP_OK) return 0;
        pos+=sizeof(seg);
        if(seg.data_len>cap-pos || seg.data_len%4 || (!i && seg.data_len<sizeof(esp_app_desc_t))) return 0;
        pos+=seg.data_len;
    }
    uint32_t len=(pos+16)/16*16+32;
    if(len>cap) return 0;
    uint32_t padded=(len+65535)&~65535u;
    uint32_t full[8], body[8], verified[8]={0};
    if(bootloader_sha256_flash_contents(part.offset,padded+4096,(uint8_t*)full)!=ESP_OK ||
        memcmp(full,hash,32) ||
        bootloader_sha256_flash_contents(part.offset,padded,(uint8_t*)body)!=ESP_OK) return 0;
    const uint8_t *tail=bootloader_mmap(part.offset+len,padded+4096-len);
    if(!tail) return 0;
    bool ok=true;
    for(uint32_t i=0;i<padded-len;i++) if(tail[i]!=255){ok=false;break;}
    const ets_secure_boot_signature_t *sig=(const void*)(tail+padded-len);
    const ets_secure_boot_key_digests_t keys={.key_digests={af_boot_pin,NULL,NULL},.allow_key_revoke=false};
    ok=ok && ets_secure_boot_verify_signature(sig,(uint8_t*)body,&keys,(uint8_t*)verified)==SB_SUCCESS &&
        !memcmp(verified,body,32);
    bootloader_munmap(tail);
    if(!ok) return 0;
    esp_app_desc_t desc;
    esp_image_metadata_t meta={0};
    return bootloader_flash_read(part.offset+32,&desc,sizeof(desc),false)==ESP_OK &&
        desc.magic_word==ESP_APP_DESC_MAGIC_WORD && !memcmp(desc.project_name,af_boot_profile,sizeof(af_boot_profile)) &&
        esp_image_verify(ESP_IMAGE_VERIFY,&part,&meta)==ESP_OK && meta.image_len==len;
}
static bool authorized(const esp_partition_pos_t *p){
    return permitted>=0 && permitted<=1 && p->offset==base_of(permitted) && p->size==0x500000 &&
        m1_verify(permitted,expected_hash)==1;
}
