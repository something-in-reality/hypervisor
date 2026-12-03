#version 450
layout(location = 0) in vec2 position;
layout(location = 1) in vec3 colour;
layout(location = 0) flat out vec3 flat_colour;
void main() {
   gl_Position = vec4(position, 0.0, 1.0);
   flat_colour = colour;
}
