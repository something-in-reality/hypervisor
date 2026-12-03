/* Three flat-shaded triangles with last-vertex provoking, each in a render pass of its own on one
 * colour target, all drawn from the same range of one 16-bit index buffer:
 *
 *   1. indices 0 1 2;
 *   2. after a copy into the index buffer in the same command buffer, between barriers for the
 *      first draw's read and the second's, indices 3 4 5;
 *   3. the same indices with a vertex offset of 3: vertices 6 7 8.
 *
 * Each triangle covers the centre of a third of the target, and each of the nine vertices has a
 * colour of its own, so the centre of third n has the colour of vertex 3n + 2 only when the
 * driver takes the last vertex as provoking, reads the index buffer as it is at each draw, and
 * applies each draw's own vertex offset. Exits 0 when the three centres are right.
 */
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <vulkan/vulkan.h>

#include "flat_frag.h"
#include "flat_vert.h"

#define SIZE 96

#define CHECK(call)                                                            \
   do {                                                                        \
      VkResult result_ = (call);                                               \
      if (result_ != VK_SUCCESS) {                                             \
         fprintf(stderr, "%s: %d\n", #call, result_);                          \
         exit(2);                                                              \
      }                                                                        \
   } while (0)

struct vertex {
   float position[2];
   float colour[3];
};

static VkPhysicalDevice physical;
static VkDevice device;

static uint32_t
memory_type(uint32_t allowed, VkMemoryPropertyFlags wanted)
{
   VkPhysicalDeviceMemoryProperties properties;
   vkGetPhysicalDeviceMemoryProperties(physical, &properties);
   for (uint32_t i = 0; i < properties.memoryTypeCount; i++) {
      if ((allowed & (1u << i)) &&
          (properties.memoryTypes[i].propertyFlags & wanted) == wanted)
         return i;
   }
   fprintf(stderr, "no memory type with flags %x\n", wanted);
   exit(2);
}

/* A host-visible buffer holding `size` bytes of `data`, and its mapping. */
static VkBuffer
buffer(VkBufferUsageFlags usage, const void *data, size_t size, void **map)
{
   VkBuffer handle;
   CHECK(vkCreateBuffer(device,
                        &(VkBufferCreateInfo){
                           .sType = VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO,
                           .size = size,
                           .usage = usage,
                        },
                        NULL, &handle));
   VkMemoryRequirements requirements;
   vkGetBufferMemoryRequirements(device, handle, &requirements);
   VkDeviceMemory memory;
   CHECK(vkAllocateMemory(
      device,
      &(VkMemoryAllocateInfo){
         .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
         .allocationSize = requirements.size,
         .memoryTypeIndex =
            memory_type(requirements.memoryTypeBits,
                        VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT |
                           VK_MEMORY_PROPERTY_HOST_COHERENT_BIT),
      },
      NULL, &memory));
   CHECK(vkBindBufferMemory(device, handle, memory, 0));
   void *mapped;
   CHECK(vkMapMemory(device, memory, 0, VK_WHOLE_SIZE, 0, &mapped));
   if (data)
      memcpy(mapped, data, size);
   if (map)
      *map = mapped;
   return handle;
}

static VkShaderModule
shader(const uint32_t *code, size_t size)
{
   VkShaderModule module;
   CHECK(vkCreateShaderModule(device,
                              &(VkShaderModuleCreateInfo){
                                 .sType = VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO,
                                 .codeSize = size,
                                 .pCode = code,
                              },
                              NULL, &module));
   return module;
}

int
main(void)
{
   VkInstance instance;
   CHECK(vkCreateInstance(
      &(VkInstanceCreateInfo){
         .sType = VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
         .pApplicationInfo =
            &(VkApplicationInfo){
               .sType = VK_STRUCTURE_TYPE_APPLICATION_INFO,
               .apiVersion = VK_API_VERSION_1_3,
            },
      },
      NULL, &instance));

   uint32_t count = 1;
   VkResult found = vkEnumeratePhysicalDevices(instance, &count, &physical);
   if ((found != VK_SUCCESS && found != VK_INCOMPLETE) || count == 0) {
      fprintf(stderr, "no Vulkan device\n");
      return 2;
   }
   VkPhysicalDeviceProperties properties;
   vkGetPhysicalDeviceProperties(physical, &properties);

   VkPhysicalDeviceProvokingVertexFeaturesEXT provoking = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROVOKING_VERTEX_FEATURES_EXT,
   };
   VkPhysicalDeviceVulkan13Features vulkan13 = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES,
      .pNext = &provoking,
   };
   VkPhysicalDeviceFeatures2 features = {
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_FEATURES_2,
      .pNext = &vulkan13,
   };
   vkGetPhysicalDeviceFeatures2(physical, &features);
   if (!provoking.provokingVertexLast || !vulkan13.dynamicRendering) {
      fprintf(stderr, "%s: no last-vertex provoking or no dynamic rendering\n",
              properties.deviceName);
      return 2;
   }
   memset(&features.features, 0, sizeof(features.features));
   vulkan13 = (VkPhysicalDeviceVulkan13Features){
      .sType = VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_3_FEATURES,
      .pNext = &provoking,
      .dynamicRendering = VK_TRUE,
   };
   provoking.transformFeedbackPreservesProvokingVertex = VK_FALSE;

   uint32_t family_count = 0;
   vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, NULL);
   VkQueueFamilyProperties families[16];
   if (family_count > 16)
      family_count = 16;
   vkGetPhysicalDeviceQueueFamilyProperties(physical, &family_count, families);
   uint32_t family = 0;
   while (family < family_count &&
          !(families[family].queueFlags & VK_QUEUE_GRAPHICS_BIT))
      family++;

   CHECK(vkCreateDevice(
      physical,
      &(VkDeviceCreateInfo){
         .sType = VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
         .pNext = &features,
         .queueCreateInfoCount = 1,
         .pQueueCreateInfos =
            &(VkDeviceQueueCreateInfo){
               .sType = VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
               .queueFamilyIndex = family,
               .queueCount = 1,
               .pQueuePriorities = &(float){1.0f},
            },
         .enabledExtensionCount = 1,
         .ppEnabledExtensionNames =
            (const char *[]){VK_EXT_PROVOKING_VERTEX_EXTENSION_NAME},
      },
      NULL, &device));
   VkQueue queue;
   vkGetDeviceQueue(device, family, 0, &queue);

   /* The target. */
   const VkFormat format = VK_FORMAT_R8G8B8A8_UNORM;
   VkImage image;
   CHECK(vkCreateImage(
      device,
      &(VkImageCreateInfo){
         .sType = VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
         .imageType = VK_IMAGE_TYPE_2D,
         .format = format,
         .extent = {SIZE, SIZE, 1},
         .mipLevels = 1,
         .arrayLayers = 1,
         .samples = VK_SAMPLE_COUNT_1_BIT,
         .usage = VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT |
                  VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
      },
      NULL, &image));
   VkMemoryRequirements requirements;
   vkGetImageMemoryRequirements(device, image, &requirements);
   VkDeviceMemory image_memory;
   CHECK(vkAllocateMemory(
      device,
      &(VkMemoryAllocateInfo){
         .sType = VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
         .allocationSize = requirements.size,
         .memoryTypeIndex = memory_type(requirements.memoryTypeBits,
                                        VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT),
      },
      NULL, &image_memory));
   CHECK(vkBindImageMemory(device, image, image_memory, 0));
   const VkImageSubresourceRange whole = {
      .aspectMask = VK_IMAGE_ASPECT_COLOR_BIT,
      .levelCount = 1,
      .layerCount = 1,
   };
   VkImageView view;
   CHECK(vkCreateImageView(device,
                           &(VkImageViewCreateInfo){
                              .sType = VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO,
                              .image = image,
                              .viewType = VK_IMAGE_VIEW_TYPE_2D,
                              .format = format,
                              .subresourceRange = whole,
                           },
                           NULL, &view));

   /* Triangle n covers the centre of third n; vertex i has colour i. */
   static const float colours[9][3] = {
      {1.0f, 0.0f, 0.0f}, {0.0f, 1.0f, 0.0f}, {0.0f, 0.0f, 1.0f},
      {1.0f, 1.0f, 0.0f}, {1.0f, 0.0f, 1.0f}, {0.0f, 1.0f, 1.0f},
      {1.0f, 0.5f, 0.0f}, {0.5f, 0.0f, 1.0f}, {0.0f, 0.5f, 0.5f},
   };
   struct vertex vertices[9];
   for (uint32_t n = 0; n < 3; n++) {
      float left = -1.0f + 2.0f * n / 3.0f, right = left + 2.0f / 3.0f;
      const float positions[3][2] = {
         {left, -0.9f}, {right, -0.9f}, {(left + right) / 2.0f, 0.9f}};
      for (uint32_t v = 0; v < 3; v++) {
         memcpy(vertices[n * 3 + v].position, positions[v], sizeof(positions[v]));
         memcpy(vertices[n * 3 + v].colour, colours[n * 3 + v],
                sizeof(colours[0]));
      }
   }
   VkBuffer vertex_buffer = buffer(VK_BUFFER_USAGE_VERTEX_BUFFER_BIT, vertices,
                                   sizeof(vertices), NULL);
   VkBuffer index_buffer = buffer(VK_BUFFER_USAGE_INDEX_BUFFER_BIT |
                                     VK_BUFFER_USAGE_TRANSFER_DST_BIT,
                                  (const uint16_t[]){0, 1, 2}, 6, NULL);
   VkBuffer next_indices = buffer(VK_BUFFER_USAGE_TRANSFER_SRC_BIT,
                                  (const uint16_t[]){3, 4, 5}, 6, NULL);
   uint8_t *pixels;
   VkBuffer readback = buffer(VK_BUFFER_USAGE_TRANSFER_DST_BIT, NULL,
                              SIZE * SIZE * 4, (void **)&pixels);

   VkPipelineLayout layout;
   CHECK(vkCreatePipelineLayout(
      device,
      &(VkPipelineLayoutCreateInfo){
         .sType = VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO,
      },
      NULL, &layout));
   VkPipeline pipeline;
   CHECK(vkCreateGraphicsPipelines(
      device, VK_NULL_HANDLE, 1,
      &(VkGraphicsPipelineCreateInfo){
         .sType = VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO,
         .pNext =
            &(VkPipelineRenderingCreateInfo){
               .sType = VK_STRUCTURE_TYPE_PIPELINE_RENDERING_CREATE_INFO,
               .colorAttachmentCount = 1,
               .pColorAttachmentFormats = &format,
            },
         .stageCount = 2,
         .pStages =
            (VkPipelineShaderStageCreateInfo[]){
               {
                  .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                  .stage = VK_SHADER_STAGE_VERTEX_BIT,
                  .module = shader(flat_vert, sizeof(flat_vert)),
                  .pName = "main",
               },
               {
                  .sType = VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
                  .stage = VK_SHADER_STAGE_FRAGMENT_BIT,
                  .module = shader(flat_frag, sizeof(flat_frag)),
                  .pName = "main",
               },
            },
         .pVertexInputState =
            &(VkPipelineVertexInputStateCreateInfo){
               .sType = VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO,
               .vertexBindingDescriptionCount = 1,
               .pVertexBindingDescriptions =
                  &(VkVertexInputBindingDescription){
                     .stride = sizeof(struct vertex),
                  },
               .vertexAttributeDescriptionCount = 2,
               .pVertexAttributeDescriptions =
                  (VkVertexInputAttributeDescription[]){
                     {.location = 0, .format = VK_FORMAT_R32G32_SFLOAT},
                     {
                        .location = 1,
                        .format = VK_FORMAT_R32G32B32_SFLOAT,
                        .offset = offsetof(struct vertex, colour),
                     },
                  },
            },
         .pInputAssemblyState =
            &(VkPipelineInputAssemblyStateCreateInfo){
               .sType = VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO,
               .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST,
            },
         .pViewportState =
            &(VkPipelineViewportStateCreateInfo){
               .sType = VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO,
               .viewportCount = 1,
               .pViewports = &(VkViewport){0, 0, SIZE, SIZE, 0, 1},
               .scissorCount = 1,
               .pScissors = &(VkRect2D){.extent = {SIZE, SIZE}},
            },
         .pRasterizationState =
            &(VkPipelineRasterizationStateCreateInfo){
               .sType = VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO,
               .pNext =
                  &(VkPipelineRasterizationProvokingVertexStateCreateInfoEXT){
                     .sType =
                        VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_PROVOKING_VERTEX_STATE_CREATE_INFO_EXT,
                     .provokingVertexMode =
                        VK_PROVOKING_VERTEX_MODE_LAST_VERTEX_EXT,
                  },
               .polygonMode = VK_POLYGON_MODE_FILL,
               .cullMode = VK_CULL_MODE_NONE,
               .lineWidth = 1.0f,
            },
         .pMultisampleState =
            &(VkPipelineMultisampleStateCreateInfo){
               .sType = VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO,
               .rasterizationSamples = VK_SAMPLE_COUNT_1_BIT,
            },
         .pColorBlendState =
            &(VkPipelineColorBlendStateCreateInfo){
               .sType = VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO,
               .attachmentCount = 1,
               .pAttachments =
                  &(VkPipelineColorBlendAttachmentState){
                     .colorWriteMask = 0xf,
                  },
            },
         .layout = layout,
      },
      NULL, &pipeline));

   VkCommandPool pool;
   CHECK(vkCreateCommandPool(device,
                             &(VkCommandPoolCreateInfo){
                                .sType = VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                                .queueFamilyIndex = family,
                             },
                             NULL, &pool));
   VkCommandBuffer cmd;
   CHECK(vkAllocateCommandBuffers(
      device,
      &(VkCommandBufferAllocateInfo){
         .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
         .commandPool = pool,
         .level = VK_COMMAND_BUFFER_LEVEL_PRIMARY,
         .commandBufferCount = 1,
      },
      &cmd));
   CHECK(vkBeginCommandBuffer(cmd,
                              &(VkCommandBufferBeginInfo){
                                 .sType = VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
                              }));

   VkImageMemoryBarrier to_attachment = {
      .sType = VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER,
      .dstAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT,
      .oldLayout = VK_IMAGE_LAYOUT_UNDEFINED,
      .newLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
      .srcQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
      .dstQueueFamilyIndex = VK_QUEUE_FAMILY_IGNORED,
      .image = image,
      .subresourceRange = whole,
   };
   vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_TOP_OF_PIPE_BIT,
                        VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT, 0, 0, NULL,
                        0, NULL, 1, &to_attachment);

   for (uint32_t n = 0; n < 3; n++) {
      if (n == 1) {
         vkCmdPipelineBarrier(
            cmd, VK_PIPELINE_STAGE_VERTEX_INPUT_BIT,
            VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 1,
            &(VkMemoryBarrier){
               .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
               .srcAccessMask = VK_ACCESS_INDEX_READ_BIT,
               .dstAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
            },
            0, NULL, 0, NULL);
         vkCmdCopyBuffer(cmd, next_indices, index_buffer, 1,
                         &(VkBufferCopy){.size = 6});
         vkCmdPipelineBarrier(
            cmd, VK_PIPELINE_STAGE_TRANSFER_BIT,
            VK_PIPELINE_STAGE_VERTEX_INPUT_BIT, 0, 1,
            &(VkMemoryBarrier){
               .sType = VK_STRUCTURE_TYPE_MEMORY_BARRIER,
               .srcAccessMask = VK_ACCESS_TRANSFER_WRITE_BIT,
               .dstAccessMask = VK_ACCESS_INDEX_READ_BIT,
            },
            0, NULL, 0, NULL);
      }
      vkCmdBeginRendering(
         cmd,
         &(VkRenderingInfo){
            .sType = VK_STRUCTURE_TYPE_RENDERING_INFO,
            .renderArea = {.extent = {SIZE, SIZE}},
            .layerCount = 1,
            .colorAttachmentCount = 1,
            .pColorAttachments =
               &(VkRenderingAttachmentInfo){
                  .sType = VK_STRUCTURE_TYPE_RENDERING_ATTACHMENT_INFO,
                  .imageView = view,
                  .imageLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
                  .loadOp = n == 0 ? VK_ATTACHMENT_LOAD_OP_CLEAR
                                   : VK_ATTACHMENT_LOAD_OP_LOAD,
                  .storeOp = VK_ATTACHMENT_STORE_OP_STORE,
               },
         });
      vkCmdBindPipeline(cmd, VK_PIPELINE_BIND_POINT_GRAPHICS, pipeline);
      vkCmdBindVertexBuffers(cmd, 0, 1, &vertex_buffer, &(VkDeviceSize){0});
      vkCmdBindIndexBuffer(cmd, index_buffer, 0, VK_INDEX_TYPE_UINT16);
      vkCmdDrawIndexed(cmd, 3, 1, 0, n == 2 ? 3 : 0, 0);
      vkCmdEndRendering(cmd);
   }

   VkImageMemoryBarrier to_source = to_attachment;
   to_source.srcAccessMask = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT;
   to_source.dstAccessMask = VK_ACCESS_TRANSFER_READ_BIT;
   to_source.oldLayout = VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL;
   to_source.newLayout = VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL;
   vkCmdPipelineBarrier(cmd, VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT,
                        VK_PIPELINE_STAGE_TRANSFER_BIT, 0, 0, NULL, 0, NULL, 1,
                        &to_source);
   vkCmdCopyImageToBuffer(
      cmd, image, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, readback, 1,
      &(VkBufferImageCopy){
         .imageSubresource = {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1},
         .imageExtent = {SIZE, SIZE, 1},
      });
   CHECK(vkEndCommandBuffer(cmd));

   CHECK(vkQueueSubmit(queue, 1,
                       &(VkSubmitInfo){
                          .sType = VK_STRUCTURE_TYPE_SUBMIT_INFO,
                          .commandBufferCount = 1,
                          .pCommandBuffers = &cmd,
                       },
                       VK_NULL_HANDLE));
   CHECK(vkQueueWaitIdle(queue));

   bool right = true;
   for (uint32_t n = 0; n < 3; n++) {
      const uint8_t *pixel =
         pixels + ((SIZE / 2) * SIZE + SIZE / 6 + n * SIZE / 3) * 4;
      const float *want = colours[n * 3 + 2];
      bool same = true;
      for (uint32_t c = 0; c < 3; c++) {
         int difference = (int)pixel[c] - (int)(want[c] * 255.0f + 0.5f);
         same &= difference >= -1 && difference <= 1;
      }
      printf("triangle %u: %3u %3u %3u, vertex %u is %3.0f %3.0f %3.0f: %s\n",
             n + 1, pixel[0], pixel[1], pixel[2], n * 3 + 2, want[0] * 255.0f,
             want[1] * 255.0f, want[2] * 255.0f, same ? "right" : "WRONG");
      right &= same;
   }
   printf("%s: %s\n", properties.deviceName, right ? "pass" : "FAIL");
   return right ? 0 : 1;
}
